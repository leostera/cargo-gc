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
    layout::check_profile_dirs(profile)?;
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
    let locked = cargo_locks.is_some();
    let looked_at = SystemTime::now();
    let disk = scan_disk(profile)?;
    // If the system clock stepped backwards since the last run, a future `observed_at` cannot
    // bound recent writes: fall back to a full object scan and `run.started_at`.
    let observed_at = state.observed_at.filter(|&observed| observed <= looked_at);
    let scope = recompiled_since(&disk, run.and(observed_at));
    let prior_sizes = (!locked).then(|| state.sizes.clone());
    let Plan { mut removals, superseded, checked, outdated_dependents } =
        state.observe_and_plan(profile, &disk, run, observed_at, settings.retention, objects_scope(&scope))?;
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

    let trash = Trash::new(gc_dir.trash());
    let due = !removals.is_empty() || !superseded.is_empty();
    let busy = !locked && due;
    let Some(cargo_locks) = cargo_locks.filter(|_| due) else {
        if locked {
            state.observed_at = Some(looked_at);
            state.outdated_checked = checked;
        } else {
            state.outdated_checked = None;
            if let Some(mut prior) = prior_sizes {
                prior.retain(|artifact, _| disk.contains_key(artifact));
                state.sizes = prior;
            }
        }
        state.save(&gc_dir.state_file())?;
        if let Err(err) = trash.empty() {
            warnings.push(format!("could not empty {}: {err}", trash.dir.display()));
        }
        return Ok(report(removals, superseded, disk.len(), busy, warnings));
    };
    let planned: Vec<ArtifactId> = removals.iter().map(|removal| removal.artifact.clone()).collect();
    let removed = move_to_trash(&planned, &disk, &outdated_dependents, &trash, &mut warnings);
    let (superseded, all_superseded_removed) = remove_superseded(superseded, &mut warnings);
    remove_empty_package_dirs(profile, &removed);
    drop(cargo_locks);
    if all_superseded_removed {
        state.observed_at = Some(looked_at);
    }
    let all_removed = removals.iter().all(|removal| removed.contains(&removal.artifact));
    state.outdated_checked = if all_removed { checked } else { None };
    removals.retain(|removal| removed.contains(&removal.artifact));
    state.store.forget(&removed);
    state.sizes.retain(|artifact, _| !removed.contains(artifact));
    for set in &superseded {
        state.sizes.remove(&ArtifactId::Unit(set.unit.clone()));
    }
    state.save(&gc_dir.state_file())?;
    if let Err(err) = trash.empty() {
        warnings.push(format!("could not empty {}: {err}", trash.dir.display()));
    }
    Ok(report(removals, superseded, disk.len() - removed.len(), false, warnings))
}

/// What collecting would remove, without writing anything. A profile directory cargo-gc
/// never saw plans as its first run would.
fn dry_run(profile: &Path, gc_dir: &GcDir, run: Option<&RunEvidence>, retention: Retention) -> io::Result<Report> {
    let _state_lock = if gc_dir.exists() { Some(gc_dir.lock()?) } else { None };
    let mut warnings = Vec::new();
    let mut state = load_state(gc_dir, &mut warnings);
    let looked_at = SystemTime::now();
    let disk = scan_disk(profile)?;
    let observed_at = state.observed_at.filter(|&observed| observed <= looked_at);
    let scope = recompiled_since(&disk, run.and(observed_at));
    let Plan { removals, superseded, .. } =
        state.observe_and_plan(profile, &disk, run, observed_at, retention, objects_scope(&scope))?;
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
    superseded: Vec<Superseded>,
    checked: Option<u64>,
    outdated_dependents: BTreeMap<ArtifactId, Vec<ArtifactId>>,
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
        observed_at: Option<SystemTime>,
        retention: Retention,
        scope: objects::Scope<'_>,
    ) -> io::Result<Plan> {
        let observation = observe(disk, run, observed_at);
        self.store.observe(&observation, ArtifactId::starts_generation);
        self.sizes.retain(|artifact, _| disk.contains_key(artifact));
        self.packages.retain(|unit, _| disk.contains_key(&ArtifactId::Unit(unit.clone())));
        if let Some(run) = run {
            self.learn(profile, disk, run);
        }
        let current = self.current();
        let generation = self.store.generation();
        let last_used_of = |store: &crate::store::Store<ArtifactId>, artifact: &ArtifactId| {
            if store.ever_used(artifact) {
                let stamp = store.stamp(artifact).unwrap_or(generation);
                LastUsed::GenerationsAgo(generation.get() - stamp.get())
            } else {
                LastUsed::Never
            }
        };
        let uncapped = Retention { max_bytes: None, ..retention };
        let mut planned: Vec<Due> = self
            .store
            .plan(uncapped, |_| 0)
            .into_iter()
            .map(|artifact| Due { why: Why::Aged(last_used_of(&self.store, &artifact)), artifact })
            .collect();
        // Outdated units and extra caches follow from which units and caches there are, what
        // packages are known, and what is current: while those are as they were when none were
        // left, there are none.
        let inputs = digest(disk.values(), &self.packages, &current);
        let mut outdated_dependents = BTreeMap::new();
        let mut checked = if planned.is_empty() && self.outdated_checked == Some(inputs) {
            Some(inputs)
        } else {
            let units: Vec<UnitId> = disk
                .keys()
                .filter_map(|artifact| match artifact {
                    ArtifactId::Unit(unit) => Some(unit.clone()),
                    ArtifactId::Incremental(_) => None,
                })
                .collect();
            let fingerprints = fingerprint::read_all(profile, &units);
            let (outdated, any_spared, dependents) =
                plan_outdated(self, &current, disk, &fingerprints, &observation.used, &planned);
            planned.extend(outdated);
            outdated_dependents = dependents;
            let removed: BTreeSet<&ArtifactId> = planned.iter().map(|due| &due.artifact).collect();
            (!any_spared).then(|| {
                digest(disk.values().filter(|artifact| !removed.contains(&artifact.id)), &self.packages, &current)
            })
        };
        let mut superseded = plan_superseded(profile, &planned, scope)?;
        if retention.max_bytes.is_some() {
            let already: BTreeSet<ArtifactId> = planned.iter().map(|due| due.artifact.clone()).collect();
            measure(disk.values().filter(|artifact| !already.contains(&artifact.id)), &mut self.sizes);
            let superseded_bytes: BTreeMap<ArtifactId, u64> =
                superseded.iter().map(|set| (ArtifactId::Unit(set.unit.clone()), set.bytes)).collect();
            let sizes = &self.sizes;
            let mut remaining = self.store.clone();
            remaining.forget(&already);
            let over_cap = remaining.plan(retention, |artifact| {
                let bytes = sizes.get(artifact).map_or(0, |measured| measured.bytes);
                bytes.saturating_sub(superseded_bytes.get(artifact).copied().unwrap_or(0))
            });
            if !over_cap.is_empty() {
                // Dropping generations for `--max-size` can leave a crate more caches than units.
                checked = None;
                let over_cap_units: BTreeSet<&UnitId> = over_cap
                    .iter()
                    .filter_map(|artifact| match artifact {
                        ArtifactId::Unit(unit) => Some(unit),
                        ArtifactId::Incremental(_) => None,
                    })
                    .collect();
                superseded.retain(|set| !over_cap_units.contains(&set.unit));
                planned.extend(
                    over_cap
                        .into_iter()
                        .map(|artifact| Due { why: Why::Aged(last_used_of(&self.store, &artifact)), artifact }),
                );
            }
        }
        measure(planned.iter().map(|due| &disk[&due.artifact]), &mut self.sizes);
        let sizes = &self.sizes;
        let removals = planned
            .into_iter()
            .map(|Due { artifact, why }| Removal {
                bytes: sizes.get(&artifact).map_or(0, |measured| measured.bytes),
                why,
                artifact,
            })
            .collect();
        Ok(Plan { removals, superseded, checked, outdated_dependents })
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

fn digest<'a>(
    artifacts: impl Iterator<Item = &'a DiskArtifact>,
    packages: &BTreeMap<UnitId, PackageVersion>,
    current: &Current,
) -> u64 {
    let mut hasher = DefaultHasher::new();
    for artifact in artifacts {
        artifact.id.hash(&mut hasher);
        artifact.modified.and_then(state::unix_nanos).hash(&mut hasher);
        if let ArtifactId::Unit(unit) = &artifact.id {
            packages.get(unit).hash(&mut hasher);
        }
    }
    current.hash(&mut hasher);
    hasher.finish()
}

/// The outdated units, and the incremental caches beyond what the units left can use, of
/// what `planned` does not already remove, and whether any were spared only because `used`
/// protected them.
fn plan_outdated(
    state: &State,
    current: &Current,
    disk: &BTreeMap<ArtifactId, DiskArtifact>,
    fingerprints: &BTreeMap<UnitId, Fingerprint>,
    used: &BTreeSet<ArtifactId>,
    planned: &[Due],
) -> (Vec<Due>, bool, BTreeMap<ArtifactId, Vec<ArtifactId>>) {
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
    let empty = BTreeSet::new();
    let all_outdated = outdated::outdated_ordered(&facts, current, &empty).order;
    let spared_outdated = all_outdated.iter().any(|unit| !planned.contains(unit) && used.contains(unit));
    let ordered = outdated::outdated_ordered(&facts, current, used);
    let outdated_order: Vec<ArtifactId> = ordered.order.into_iter().filter(|unit| !planned.contains(unit)).collect();
    let outdated_set: BTreeSet<&ArtifactId> = outdated_order.iter().collect();
    let outdated_dependents: BTreeMap<ArtifactId, Vec<ArtifactId>> = ordered
        .dependents
        .into_iter()
        .filter(|(unit, _)| outdated_set.contains(unit))
        .map(|(unit, deps)| (unit, deps.into_iter().filter(|dep| outdated_set.contains(dep)).collect::<Vec<_>>()))
        .filter(|(_, deps)| !deps.is_empty())
        .collect();

    let mut units_left: BTreeMap<String, usize> = BTreeMap::new();
    for (unit, fingerprint) in fingerprints {
        let artifact = ArtifactId::Unit(unit.clone());
        if let Some(krate) = &fingerprint.krate
            && !planned.contains(&artifact)
            && !outdated_set.contains(&artifact)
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
    let all_extra = outdated::extra_caches(&caches, &units_left, &empty);
    let spared_extra = all_extra.iter().any(|cache| used.contains(cache));
    let extra = all_extra.into_iter().filter(|cache| !used.contains(cache));

    let outdated = outdated_order.into_iter().map(|artifact| Due { artifact, why: Why::Outdated });
    let due = outdated.chain(extra.map(|artifact| Due { artifact, why: Why::ExtraCache })).collect();
    (due, spared_outdated || spared_extra, outdated_dependents)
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

/// An artifact whose size on disk needs measuring, and its modification time when seen.
struct Stale<'a> {
    artifact: &'a DiskArtifact,
    modified_ns: Option<u64>,
}

/// Records in `sizes` the bytes each of `artifacts` takes on disk. One that was not written
/// since it was measured keeps its size; the others are measured, on a few threads: measuring
/// is a walk of everything under an artifact, and a first run measures a whole directory.
fn measure<'a>(artifacts: impl Iterator<Item = &'a DiskArtifact>, sizes: &mut BTreeMap<ArtifactId, Measured>) {
    let stale: Vec<Stale<'a>> = artifacts
        .map(|artifact| Stale { artifact, modified_ns: artifact.modified.and_then(state::unix_nanos) })
        .filter(|entry| {
            let measured_at = sizes.get(&entry.artifact.id).and_then(|measured| measured.modified_ns);
            measured_at.is_none() || measured_at != entry.modified_ns
        })
        .collect();
    let bytes = layout::parallel_map(&stale, |entry| entry.artifact.paths.iter().map(|path| disk_usage(path)).sum());
    for (Stale { artifact, modified_ns }, bytes) in stale.into_iter().zip(bytes) {
        sizes.insert(artifact.id.clone(), Measured { bytes, modified_ns });
    }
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
fn plan_superseded(profile: &Path, planned: &[Due], scope: objects::Scope) -> io::Result<Vec<Superseded>> {
    let removed: BTreeSet<&UnitId> = planned
        .iter()
        .filter_map(|due| match &due.artifact {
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
fn remove_superseded(planned: Vec<Superseded>, warnings: &mut Vec<String>) -> (Vec<Superseded>, bool) {
    let mut all_removed = true;
    let removed = planned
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
                all_removed = false;
                set.bytes = 0;
            }
            (!set.files.is_empty()).then_some(set)
        })
        .collect();
    (removed, all_removed)
}

/// Moves each planned artifact into the trash, its fingerprint first. Returns the artifacts
/// Cargo no longer sees: those whose first path moved.
fn move_to_trash(
    plan: &[ArtifactId],
    disk: &BTreeMap<ArtifactId, DiskArtifact>,
    blocked_by: &BTreeMap<ArtifactId, Vec<ArtifactId>>,
    trash: &Trash,
    warnings: &mut Vec<String>,
) -> BTreeSet<ArtifactId> {
    let mut removed = BTreeSet::new();
    for artifact in plan {
        if blocked_by.get(artifact).is_some_and(|deps| deps.iter().any(|dep| !removed.contains(dep))) {
            continue;
        }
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
    verified: std::cell::Cell<bool>,
}

impl Trash {
    fn new(dir: PathBuf) -> Self {
        Self { dir, next: std::cell::Cell::new(0), verified: std::cell::Cell::new(false) }
    }

    fn take(&self, path: &Path) -> io::Result<()> {
        if !self.verified.get() {
            match fs::symlink_metadata(&self.dir) {
                Ok(metadata) if metadata.is_dir() => self.verified.set(true),
                Ok(_) => return Err(io::Error::other(format!("{} is not a real directory", self.dir.display()))),
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(err),
            }
        }
        loop {
            let n = self.next.get();
            self.next.set(n + 1);
            let destination = self.dir.join(format!("{}-{n}", std::process::id()));
            if fs::symlink_metadata(&destination).is_ok() {
                continue;
            }
            return match fs::rename(path, &destination) {
                Ok(()) => Ok(()),
                // No trash yet, or it was removed: make it and move again.
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    layout::create_real_dir(&self.dir)?;
                    self.verified.set(true);
                    fs::rename(path, destination)
                }
                Err(err) => Err(err),
            };
        }
    }

    /// Deletes everything in the trash, including what an interrupted run left there, on a
    /// few threads: each entry is one moved path, a file or a whole tree, and they share
    /// nothing.
    fn empty(&self) -> io::Result<()> {
        let entries = layout::entries(&self.dir)?;
        let deleted = layout::parallel_map(&entries, |entry| {
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                return fs::remove_dir_all(&path);
            }
            // Windows deletes a link to a directory as a directory.
            fs::remove_file(&path).or_else(|err| fs::remove_dir(&path).map_err(|_| err))
        });
        deleted.into_iter().collect::<io::Result<()>>()?;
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
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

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
    fn a_trash_that_is_gone_is_made_again() {
        let dir = tempfile::tempdir().unwrap();
        let trash = Trash::new(dir.path().join("trash"));
        let file = |name: &str| {
            fs::write(dir.path().join(name), b"x").unwrap();
            dir.path().join(name)
        };
        trash.take(&file("one")).unwrap();
        fs::remove_dir_all(&trash.dir).unwrap();
        trash.take(&file("two")).unwrap();
        assert_eq!(fs::read_dir(&trash.dir).unwrap().count(), 1);
        // What is not there to move is still an error.
        let missing = trash.take(&dir.path().join("three")).unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
    }

    #[cfg(unix)]
    #[test]
    fn emptying_the_trash_deletes_links_and_keeps_what_they_lead_to() {
        let dir = tempfile::tempdir().unwrap();
        let trash = Trash::new(dir.path().join("trash"));
        let (kept_dir, kept_file) = (dir.path().join("dir"), dir.path().join("dir/file"));
        fs::create_dir_all(&kept_dir).unwrap();
        fs::write(&kept_file, b"x").unwrap();
        fs::create_dir(&trash.dir).unwrap();
        std::os::unix::fs::symlink(&kept_dir, trash.dir.join("1-0")).unwrap();
        std::os::unix::fs::symlink(&kept_file, trash.dir.join("1-1")).unwrap();
        trash.empty().unwrap();
        assert!(!trash.dir.exists());
        assert!(kept_file.is_file());
    }

    /// A directory that cannot be written keeps what is in it from being deleted.
    #[cfg(unix)]
    #[test]
    fn what_cannot_be_deleted_from_the_trash_is_an_error_and_the_rest_goes() {
        let dir = tempfile::tempdir().unwrap();
        let trash = Trash::new(dir.path().join("trash"));
        let held = trash.dir.join("1-0");
        fs::create_dir_all(&held).unwrap();
        fs::write(held.join("file"), b"x").unwrap();
        for n in 1..20 {
            fs::write(trash.dir.join(format!("1-{n}")), b"x").unwrap();
        }
        let allow = |mode| fs::set_permissions(&held, fs::Permissions::from_mode(mode)).unwrap();
        allow(0o555);
        if trash.empty().is_ok() {
            // Whoever runs this may delete anything.
            return;
        }
        allow(0o755);
        assert_eq!(fs::read_dir(&trash.dir).unwrap().count(), 1);
        trash.empty().unwrap();
        assert!(!trash.dir.exists());
    }

    #[test]
    fn collect_profile_empties_trash_left_by_an_interrupted_run_even_when_nothing_is_due() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("debug");
        fs::create_dir_all(profile.join("build")).unwrap();
        fs::write(profile.join(".cargo-lock"), b"").unwrap();
        let leftover = profile.join(".cargo-gc/trash/99999-0/stale-unit");
        fs::create_dir_all(&leftover).unwrap();
        fs::write(leftover.join("artifact.rlib"), vec![7u8; 4096]).unwrap();

        let settings = Settings { retention: Retention::default(), dry_run: false };
        let report = collect_profile(&profile, None, settings).unwrap();
        assert!(report.removals.is_empty());
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        assert!(!profile.join(".cargo-gc/trash").exists(), "leftover trash was not emptied");
    }

    #[test]
    fn emptying_the_trash_takes_what_an_interrupted_run_left_too() {
        let dir = tempfile::tempdir().unwrap();
        let trash = Trash::new(dir.path().join("trash"));
        trash.empty().unwrap();
        for n in 0..40 {
            fs::create_dir_all(trash.dir.join(format!("1-{n}/deep/er"))).unwrap();
            fs::write(trash.dir.join(format!("1-{n}/deep/er/file")), b"x").unwrap();
            fs::write(trash.dir.join(format!("2-{n}")), b"x").unwrap();
        }
        trash.empty().unwrap();
        assert!(!trash.dir.exists());
    }

    #[test]
    fn sizes_are_measured_once_and_again_only_after_a_write() {
        let dir = tempfile::tempdir().unwrap();
        let written_at = |second| Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(second));
        let mut caches: Vec<DiskArtifact> = ["one", "two", "three"]
            .iter()
            .map(|name| DiskArtifact {
                id: ArtifactId::Incremental((*name).to_owned()),
                paths: vec![dir.path().join(name)],
                modified: written_at(1),
            })
            .collect();
        caches[1].modified = None;
        let write = |len| caches.iter().for_each(|cache| fs::write(&cache.paths[0], vec![7u8; len]).unwrap());
        let mut sizes = BTreeMap::new();
        write(20_000);
        measure(caches.iter(), &mut sizes);
        let first = disk_usage(&caches[0].paths[0]);
        assert!(first >= 20_000);
        assert!(caches.iter().all(|cache| sizes[&cache.id].bytes == first));

        // Written since, with no time to tell by, and not written since as far as is known.
        write(200_000);
        caches[0].modified = written_at(2);
        measure(caches.iter(), &mut sizes);
        assert!(sizes[&caches[0].id].bytes > first && sizes[&caches[1].id].bytes > first);
        assert_eq!(sizes[&caches[2].id].bytes, first);
    }

    #[cfg(unix)]
    #[test]
    fn a_profile_with_a_symlinked_subdirectory_is_refused() {
        for sub in ["incremental", "build", ".fingerprint", "deps", "examples", ".cargo-gc", ".cargo-gc/trash"] {
            let dir = tempfile::tempdir().unwrap();
            let profile = dir.path().join("debug");
            let victim = dir.path().join("victim");
            fs::create_dir_all(profile.join(".fingerprint")).unwrap();
            fs::create_dir_all(profile.join("build")).unwrap();
            fs::create_dir_all(profile.join(".cargo-gc")).unwrap();
            fs::write(profile.join(".cargo-lock"), b"").unwrap();
            fs::create_dir_all(victim.join("my-documents")).unwrap();
            fs::write(victim.join("my-documents/thesis.txt"), b"keep").unwrap();

            let link = profile.join(sub);
            if link.exists() {
                fs::remove_dir_all(&link).unwrap();
            }
            std::os::unix::fs::symlink(&victim, &link).unwrap();

            for dry_run in [false, true] {
                let settings = Settings { retention: Retention::default(), dry_run };
                let err = collect_profile(&profile, None, settings).expect_err(sub);
                assert!(err.to_string().contains("not a real directory"), "{sub}: {err}");
            }
            assert!(victim.join("my-documents/thesis.txt").is_file(), "{sub}");
            assert!(!victim.join("lock").exists(), "{sub}");
            assert!(!victim.join("state.json").exists(), "{sub}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_profile_or_lock_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let real_profile = dir.path().join("real");
        fs::create_dir_all(real_profile.join("build")).unwrap();
        fs::write(real_profile.join(".cargo-lock"), b"").unwrap();
        let linked_profile = dir.path().join("debug");
        std::os::unix::fs::symlink(&real_profile, &linked_profile).unwrap();
        let settings = Settings { retention: Retention::default(), dry_run: false };
        let err = collect_profile(&linked_profile, None, settings).unwrap_err();
        assert!(err.to_string().contains("not a real directory"), "{err}");

        // A symlink at a Cargo lock or state file is refused too.
        for file in [".cargo-lock", ".cargo-build-lock", ".cargo-gc/lock", ".cargo-gc/state.json"] {
            let dir = tempfile::tempdir().unwrap();
            let profile = dir.path().join("debug");
            let victim = dir.path().join("victim.txt");
            fs::write(&victim, b"precious").unwrap();
            fs::create_dir_all(profile.join("build")).unwrap();
            fs::create_dir_all(profile.join(".cargo-gc")).unwrap();
            fs::write(profile.join(".cargo-lock"), b"").unwrap();
            let link = profile.join(file);
            if link.exists() {
                fs::remove_file(&link).unwrap();
            }
            std::os::unix::fs::symlink(&victim, &link).unwrap();
            let err = collect_profile(&profile, None, settings).expect_err(file);
            assert!(err.to_string().contains("not a regular file"), "{file}: {err}");
            assert_eq!(fs::read(&victim).unwrap(), b"precious", "{file}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn trash_refuses_a_symlinked_trash_directory() {
        let dir = tempfile::tempdir().unwrap();
        let victim = dir.path().join("victim");
        fs::create_dir_all(victim.join("precious")).unwrap();
        fs::write(victim.join("precious/file.txt"), b"keep").unwrap();
        let trash_link = dir.path().join("trash");
        std::os::unix::fs::symlink(&victim, &trash_link).unwrap();
        let item = dir.path().join("item");
        fs::write(&item, b"x").unwrap();

        let trash = Trash::new(trash_link);
        assert!(trash.take(&item).is_err());
        assert!(trash.empty().is_err());
        assert!(item.is_file());
        assert!(victim.join("precious/file.txt").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn superseded_objects_are_not_missed_after_a_busy_or_concurrent_build() {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        use std::time::{Duration, UNIX_EPOCH};

        let set_mtime = |path: &Path, time: SystemTime| {
            let dur = time.duration_since(UNIX_EPOCH).unwrap();
            let ts =
                libc::timespec { tv_sec: dur.as_secs() as libc::time_t, tv_nsec: dur.subsec_nanos() as libc::c_long };
            let times = [ts, ts];
            let cpath = CString::new(path.as_os_str().as_bytes()).unwrap();
            // SAFETY: valid nul-terminated path and two-element timespec array.
            let rc =
                unsafe { libc::utimensat(libc::AT_FDCWD, cpath.as_ptr(), times.as_ptr(), libc::AT_SYMLINK_NOFOLLOW) };
            assert_eq!(rc, 0);
        };

        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("debug");
        let hash = "0123456789abcdef";
        let unit_dir = profile.join("build/app").join(hash);
        let fp_dir = unit_dir.join("fingerprint");
        let out_dir = unit_dir.join("out");
        fs::create_dir_all(&fp_dir).unwrap();
        fs::create_dir_all(&out_dir).unwrap();
        fs::write(profile.join(".cargo-lock"), b"").unwrap();
        fs::write(fp_dir.join("bin-app"), "0100000000000000").unwrap();
        fs::write(fp_dir.join("bin-app.json"), r#"{"rustc":7,"deps":[]}"#).unwrap();

        let t0 = SystemTime::now() - Duration::from_secs(60);
        let ts = fp_dir.join("invoked.timestamp");
        fs::write(&ts, b"").unwrap();
        set_mtime(&ts, t0);
        let old_obj = out_dir.join("app.cgu0.0001aaa.rcgu.o");
        fs::write(&old_obj, b"old").unwrap();
        set_mtime(&old_obj, t0 + Duration::from_secs(1));

        let unit = UnitId {
            layout: layout::Layout::Split,
            package: "app".into(),
            hash: layout::UnitHash::parse(hash).unwrap(),
        };
        let evidence = |started_at| RunEvidence {
            used: BTreeSet::from([ArtifactId::Unit(unit.clone())]),
            packages: BTreeMap::new(),
            lockfiles: BTreeSet::new(),
            started_at,
        };
        let settings = Settings { retention: Retention::default(), dry_run: false };

        // Baseline run establishes `observed_at`.
        collect_profile(&profile, Some(&evidence(t0)), settings).unwrap();

        // A later compile updates `invoked.timestamp` and writes new objects, leaving `old_obj` superseded.
        let t1 = SystemTime::now();
        set_mtime(&ts, t1);
        let new_obj = out_dir.join("app.cgu0.0002bbb.rcgu.o");
        fs::write(&new_obj, b"new").unwrap();
        set_mtime(&new_obj, t1 + Duration::from_secs(1));

        // While Cargo holds its lock, cargo-gc skips collection and must not advance `observed_at` past `t1`.
        let cargo_lock = fs::File::options().read(true).write(true).open(profile.join(".cargo-lock")).unwrap();
        cargo_lock.lock().unwrap();
        let busy = collect_profile(&profile, Some(&evidence(t1)), settings).unwrap();
        assert!(busy.busy);
        assert!(old_obj.is_file());
        drop(cargo_lock);

        // Once Cargo releases the lock, the next wrapped run must still collect the superseded object.
        let after = collect_profile(&profile, Some(&evidence(SystemTime::now())), settings).unwrap();
        assert!(!after.busy);
        assert!(!old_obj.exists(), "superseded object was missed after a busy run");
        assert!(new_obj.is_file());
    }

    #[cfg(unix)]
    #[test]
    fn outdated_unit_spared_as_used_is_still_collected_on_the_next_run() {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        use std::time::{Duration, UNIX_EPOCH};

        let set_mtime = |path: &Path, time: SystemTime| {
            let dur = time.duration_since(UNIX_EPOCH).unwrap();
            let ts =
                libc::timespec { tv_sec: dur.as_secs() as libc::time_t, tv_nsec: dur.subsec_nanos() as libc::c_long };
            let times = [ts, ts];
            let cpath = CString::new(path.as_os_str().as_bytes()).unwrap();
            // SAFETY: valid nul-terminated path and two-element timespec array.
            let rc =
                unsafe { libc::utimensat(libc::AT_FDCWD, cpath.as_ptr(), times.as_ptr(), libc::AT_SYMLINK_NOFOLLOW) };
            assert_eq!(rc, 0);
        };

        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("debug");
        let lockfile = dir.path().join("Cargo.lock");
        fs::create_dir_all(profile.join("build")).unwrap();
        fs::write(profile.join(".cargo-lock"), b"").unwrap();
        fs::write(&lockfile, "version = 4\n\n[[package]]\nname = \"dep\"\nversion = \"0.1.0\"\n").unwrap();

        let write_unit = |hash: &str, fp_hash: &str, mtime: SystemTime| {
            let fp_dir = profile.join("build/dep").join(hash).join("fingerprint");
            let out_dir = profile.join("build/dep").join(hash).join("out");
            fs::create_dir_all(&fp_dir).unwrap();
            fs::create_dir_all(&out_dir).unwrap();
            fs::write(fp_dir.join("lib-dep"), fp_hash).unwrap();
            fs::write(fp_dir.join("lib-dep.json"), r#"{"rustc":7,"deps":[]}"#).unwrap();
            let ts = fp_dir.join("invoked.timestamp");
            fs::write(&ts, b"").unwrap();
            set_mtime(&ts, mtime);
            fs::write(out_dir.join("libdep.rlib"), b"x").unwrap();
        };

        let u0 = UnitId {
            layout: layout::Layout::Split,
            package: "dep".into(),
            hash: layout::UnitHash::parse("0123456789abcdef").unwrap(),
        };
        let u1 = UnitId {
            layout: layout::Layout::Split,
            package: "dep".into(),
            hash: layout::UnitHash::parse("fedcba9876543210").unwrap(),
        };
        let settings = Settings { retention: Retention::default(), dry_run: false };

        // 1. Track dep v0.1.0 (`u0`).
        let t0 = SystemTime::now() - Duration::from_secs(60);
        write_unit(u0.hash.as_str(), "0100000000000000", t0);
        let run_v1 = RunEvidence {
            used: BTreeSet::from([ArtifactId::Unit(u0.clone())]),
            packages: BTreeMap::from([(u0.clone(), PackageVersion { name: "dep".into(), version: "0.1.0".into() })]),
            lockfiles: BTreeSet::from([lockfile.clone()]),
            started_at: t0,
        };
        collect_profile(&profile, Some(&run_v1), settings).unwrap();

        // 2. External build touches `u0`, then Cargo.lock moves to dep v0.2.0.
        let t1 = SystemTime::now();
        write_unit(u0.hash.as_str(), "0100000000000000", t1);
        fs::write(&lockfile, "version = 4\n\n[[package]]\nname = \"dep\"\nversion = \"0.2.0\"\n").unwrap();

        // 3. First build on v0.2.0 spares `u0` because it was written since `observed_at`.
        let t2 = SystemTime::now();
        write_unit(u1.hash.as_str(), "0200000000000000", t2);
        let run_v2 = RunEvidence {
            used: BTreeSet::from([ArtifactId::Unit(u1.clone())]),
            packages: BTreeMap::from([(u1.clone(), PackageVersion { name: "dep".into(), version: "0.2.0".into() })]),
            lockfiles: BTreeSet::from([lockfile.clone()]),
            started_at: t2,
        };
        while SystemTime::now() <= t2 {
            std::hint::spin_loop();
        }
        collect_profile(&profile, Some(&run_v2), settings).unwrap();
        assert!(profile.join("build/dep").join(u0.hash.as_str()).is_dir(), "spared while recently written");

        // 4. On the next run, `u0` is no longer in `used` and must be collected as outdated
        //    rather than skipped by a stale `outdated_checked` digest.
        let next = collect_profile(&profile, None, settings).unwrap();
        assert!(!profile.join("build/dep").join(u0.hash.as_str()).exists(), "outdated unit stuck: {next:?}");
        assert!(profile.join("build/dep").join(u1.hash.as_str()).is_dir());
    }

    #[test]
    fn max_size_counts_only_artifacts_left_after_removing_outdated_units() {
        use std::num::NonZeroU64;

        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("debug");
        let lockfile = dir.path().join("Cargo.lock");
        fs::create_dir_all(profile.join("build")).unwrap();
        fs::write(profile.join(".cargo-lock"), b"").unwrap();
        let write_lock = |dep_ver: &str| {
            fs::write(
                &lockfile,
                format!(
                    "version = 4\n\n[[package]]\nname = \"util\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"dep\"\nversion = \"{dep_ver}\"\n"
                ),
            )
            .unwrap();
        };
        write_lock("0.1.0");

        let write_unit = |pkg: &str, hash: &str, fp_hash: &str, payload_bytes: usize| {
            let fp_dir = profile.join("build").join(pkg).join(hash).join("fingerprint");
            let out_dir = profile.join("build").join(pkg).join(hash).join("out");
            fs::create_dir_all(&fp_dir).unwrap();
            fs::create_dir_all(&out_dir).unwrap();
            fs::write(fp_dir.join(format!("lib-{pkg}")), fp_hash).unwrap();
            fs::write(fp_dir.join(format!("lib-{pkg}.json")), r#"{"rustc":7,"deps":[]}"#).unwrap();
            fs::write(fp_dir.join("invoked.timestamp"), b"").unwrap();
            fs::write(out_dir.join(format!("lib{pkg}.rlib")), vec![5u8; payload_bytes]).unwrap();
            UnitId { layout: layout::Layout::Split, package: pkg.into(), hash: layout::UnitHash::parse(hash).unwrap() }
        };

        let uncapped = Settings {
            retention: Retention { keep: NonZeroU64::new(8).unwrap(), max_bytes: None, drop_unused: false },
            dry_run: false,
        };
        let run = |unit: &UnitId, name: &str, version: &str| RunEvidence {
            used: BTreeSet::from([ArtifactId::Unit(unit.clone())]),
            packages: BTreeMap::from([(unit.clone(), PackageVersion { name: name.into(), version: version.into() })]),
            lockfiles: BTreeSet::from([lockfile.clone()]),
            started_at: SystemTime::now(),
        };

        // Gen 1: valid `util` (32 KiB).
        let util = write_unit("util", "1111111111111111", "0100000000000000", 32 * 1024);
        collect_profile(&profile, Some(&run(&util, "util", "0.1.0")), uncapped).unwrap();

        // Gen 2: large `dep` v0.1.0 (128 KiB), about to become outdated.
        let dep_old = write_unit("dep", "2222222222222222", "0200000000000000", 128 * 1024);
        collect_profile(&profile, Some(&run(&dep_old, "dep", "0.1.0")), uncapped).unwrap();

        // Bump `dep` to v0.2.0 and build Gen 3 (`dep` v0.2.0, 32 KiB) under a cap big enough
        // to hold both `util` and `dep` v0.2.0 once outdated `dep` v0.1.0 is removed.
        write_lock("0.2.0");
        let dep_new = write_unit("dep", "3333333333333333", "0300000000000000", 32 * 1024);
        let cap = disk_usage(&profile.join("build/util/1111111111111111"))
            + disk_usage(&profile.join("build/dep/3333333333333333"))
            + 8 * 1024;
        let capped = Settings {
            retention: Retention { keep: NonZeroU64::new(8).unwrap(), max_bytes: Some(cap), drop_unused: false },
            dry_run: false,
        };
        collect_profile(&profile, Some(&run(&dep_new, "dep", "0.2.0")), capped).unwrap();

        assert!(!profile.join("build/dep/2222222222222222").exists(), "outdated dep v0.1.0 should be removed");
        assert!(profile.join("build/dep/3333333333333333").is_dir(), "current dep v0.2.0 should stay");
        assert!(
            profile.join("build/util/1111111111111111").is_dir(),
            "valid Gen 1 util fits under --max-size once outdated dep is removed"
        );
    }

    #[test]
    fn empty_package_dirs_are_not_removed_after_cargo_locks_are_released() {
        use std::fs::{File, TryLockError};
        use std::num::NonZeroU64;
        use std::sync::{Arc, Barrier};

        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("debug");
        let stale_pkg = profile.join("build/stale_pkg");
        let stale_unit = stale_pkg.join("0123456789abcdef");
        fs::create_dir_all(stale_unit.join("fingerprint")).unwrap();
        fs::write(stale_unit.join("fingerprint/invoked.timestamp"), b"").unwrap();
        fs::write(profile.join(".cargo-lock"), b"").unwrap();

        // Populate trash with enough files that `trash.empty()` takes noticeable time after
        // `cargo_locks` are dropped, widening the window for a waiting Cargo build.
        let pre_trash = profile.join(".cargo-gc/trash/pre-0");
        fs::create_dir_all(&pre_trash).unwrap();
        for i in 0..1500 {
            fs::write(pre_trash.join(format!("f-{i}")), b"x").unwrap();
        }

        // Seed state at generation 1 with `stale_pkg` adopted (gen 0), so `--keep 1` removes it.
        let live_unit = profile.join("build/live_pkg/fedcba9876543210");
        fs::create_dir_all(live_unit.join("fingerprint")).unwrap();
        fs::write(live_unit.join("fingerprint/invoked.timestamp"), b"").unwrap();
        let live_id = ArtifactId::Unit(UnitId {
            layout: layout::Layout::Split,
            package: "live_pkg".into(),
            hash: layout::UnitHash::parse("fedcba9876543210").unwrap(),
        });
        let run = RunEvidence {
            used: BTreeSet::from([live_id]),
            packages: BTreeMap::new(),
            lockfiles: BTreeSet::new(),
            started_at: SystemTime::now(),
        };
        let settings = Settings {
            retention: Retention { keep: NonZeroU64::new(1).unwrap(), max_bytes: None, drop_unused: false },
            dry_run: false,
        };

        let lock_path = profile.join(".cargo-lock");
        let pkg_for_cargo = stale_pkg.clone();
        let started = Arc::new(Barrier::new(2));
        let cargo_done = Arc::new(Barrier::new(2));
        let started_t = Arc::clone(&started);
        let cargo_done_t = Arc::clone(&cargo_done);

        // Simulated concurrent Cargo: waits until `collect_profile` holds `.cargo-lock`, then
        // blocks on `.cargo-lock` so it acquires it immediately upon `drop(cargo_locks)` and
        // creates `build/stale_pkg` as a new build would.
        let cargo = std::thread::spawn(move || {
            let file = File::options().read(true).write(true).open(&lock_path).unwrap();
            started_t.wait();
            loop {
                match file.try_lock() {
                    Err(TryLockError::WouldBlock) => break,
                    Ok(()) => {
                        file.unlock().unwrap();
                        std::thread::yield_now();
                    }
                    Err(TryLockError::Error(err)) => panic!("{err}"),
                }
            }
            file.lock().unwrap();
            fs::create_dir_all(&pkg_for_cargo).unwrap();
            // Hold `.cargo-lock` until `collect_profile` finishes.
            cargo_done_t.wait();
            assert!(pkg_for_cargo.is_dir(), "cargo-gc deleted build/stale_pkg while Cargo held .cargo-lock");
            drop(file);
        });

        started.wait();
        let report = collect_profile(&profile, Some(&run), settings).unwrap();
        assert_eq!(report.removals.len(), 1);
        cargo_done.wait();
        cargo.join().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn partial_outdated_removal_keeps_root_witness_so_dependents_are_not_orphaned() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("debug");
        let lockfile = dir.path().join("Cargo.lock");
        fs::create_dir_all(profile.join("build")).unwrap();
        fs::write(profile.join(".cargo-lock"), b"").unwrap();
        let write_lock = |dep_ver: &str| {
            fs::write(
                &lockfile,
                format!(
                    "version = 4\n\n[[package]]\nname = \"a_dep\"\nversion = \"{dep_ver}\"\n\n[[package]]\nname = \"m_lib\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"z_app\"\nversion = \"0.1.0\"\n"
                ),
            )
            .unwrap();
        };
        write_lock("0.1.0");

        let le_hex = |v: u64| v.to_le_bytes().iter().map(|b| format!("{b:02x}")).collect::<String>();
        let write_unit = |pkg: &str, hash: &str, fp: u64, deps: &[u64]| {
            let fp_dir = profile.join("build").join(pkg).join(hash).join("fingerprint");
            let out_dir = profile.join("build").join(pkg).join(hash).join("out");
            fs::create_dir_all(&fp_dir).unwrap();
            fs::create_dir_all(&out_dir).unwrap();
            fs::write(fp_dir.join(format!("lib-{pkg}")), le_hex(fp)).unwrap();
            let deps_json: Vec<String> = deps.iter().map(|d| format!("[1,\"d\",false,{d}]")).collect();
            fs::write(
                fp_dir.join(format!("lib-{pkg}.json")),
                format!(r#"{{"rustc":7,"deps":[{}]}}"#, deps_json.join(",")),
            )
            .unwrap();
            fs::write(fp_dir.join("invoked.timestamp"), b"").unwrap();
            fs::write(out_dir.join(format!("lib{pkg}.rlib")), b"x").unwrap();
            UnitId { layout: layout::Layout::Split, package: pkg.into(), hash: layout::UnitHash::parse(hash).unwrap() }
        };

        let dep_old = write_unit("a_dep", "1111111111111111", 100, &[]);
        let lib_old = write_unit("m_lib", "2222222222222222", 200, &[100]);
        let app_old = write_unit("z_app", "3333333333333333", 300, &[200]);

        let settings = Settings { retention: Retention::default(), dry_run: false };
        let run_v1 = RunEvidence {
            used: BTreeSet::from([
                ArtifactId::Unit(dep_old.clone()),
                ArtifactId::Unit(lib_old.clone()),
                ArtifactId::Unit(app_old.clone()),
            ]),
            packages: BTreeMap::from([
                (dep_old.clone(), PackageVersion { name: "a_dep".into(), version: "0.1.0".into() }),
                (lib_old.clone(), PackageVersion { name: "m_lib".into(), version: "0.1.0".into() }),
                (app_old.clone(), PackageVersion { name: "z_app".into(), version: "0.1.0".into() }),
            ]),
            lockfiles: BTreeSet::from([lockfile.clone()]),
            started_at: SystemTime::now(),
        };
        collect_profile(&profile, Some(&run_v1), settings).unwrap();

        // Bump `a_dep` to 0.2.0 (`m_lib` and `z_app` stay 0.1.0) and transiently block moving `z_app`.
        write_lock("0.2.0");
        let app_pkg_dir = profile.join("build/z_app");
        fs::set_permissions(&app_pkg_dir, fs::Permissions::from_mode(0o555)).unwrap();
        let blocked = collect_profile(&profile, None, settings).unwrap();
        fs::set_permissions(&app_pkg_dir, fs::Permissions::from_mode(0o755)).unwrap();
        if blocked.warnings.is_empty() {
            // Running as root ignores 0o555.
            return;
        }
        assert!(profile.join("build/z_app/3333333333333333").is_dir());

        // Once the transient error clears, retrying collection must still remove `z_app` and its
        // chain instead of having orphaned them by deleting `a_dep` first.
        collect_profile(&profile, None, settings).unwrap();
        assert!(!profile.join("build/a_dep/1111111111111111").exists());
        assert!(!profile.join("build/m_lib/2222222222222222").exists());
        assert!(
            !profile.join("build/z_app/3333333333333333").exists(),
            "z_app was permanently orphaned after its outdated dependency was deleted first"
        );
    }

    #[test]
    fn max_size_excludes_superseded_objects_and_invalidates_cached_unit_size() {
        use std::num::NonZeroU64;
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("debug");
        fs::create_dir_all(&profile).unwrap();
        fs::write(profile.join(".cargo-lock"), b"").unwrap();

        let now = SystemTime::now();
        let t0 = now - Duration::from_secs(100);
        let t1 = now - Duration::from_secs(60);

        let gen1_dir = profile.join("build/gen1/1111111111111111");
        fs::create_dir_all(gen1_dir.join("fingerprint")).unwrap();
        fs::create_dir_all(gen1_dir.join("out")).unwrap();
        fs::File::create(gen1_dir.join("fingerprint/invoked.timestamp")).unwrap().set_modified(t0).unwrap();
        fs::write(gen1_dir.join("out/libgen1-1111111111111111.rlib"), vec![b'a'; 64 * 1024]).unwrap();

        let gen1_id = ArtifactId::Unit(UnitId {
            layout: layout::Layout::Split,
            package: "gen1".into(),
            hash: layout::UnitHash::parse("1111111111111111").unwrap(),
        });
        let run1 = RunEvidence {
            used: BTreeSet::from([gen1_id.clone()]),
            packages: BTreeMap::new(),
            lockfiles: BTreeSet::new(),
            started_at: t0,
        };
        let uncapped = Settings {
            retention: Retention { keep: NonZeroU64::new(8).unwrap(), max_bytes: None, drop_unused: false },
            dry_run: false,
        };
        collect_profile(&profile, Some(&run1), uncapped).unwrap();

        // Generation 2: `app` is compiled after run1, with 64 KiB current + 192 KiB superseded.
        let t2 = SystemTime::now() + Duration::from_secs(1);
        let app_dir = profile.join("build/app/2222222222222222");
        fs::create_dir_all(app_dir.join("fingerprint")).unwrap();
        fs::create_dir_all(app_dir.join("out")).unwrap();
        fs::File::create(app_dir.join("fingerprint/invoked.timestamp")).unwrap().set_modified(t2).unwrap();
        let old_obj = app_dir.join("out/app.cgu1.old1.rcgu.o");
        let cur_obj = app_dir.join("out/app.cgu1.cur1.rcgu.o");
        fs::write(&old_obj, vec![b'o'; 192 * 1024]).unwrap();
        fs::File::options().write(true).open(&old_obj).unwrap().set_modified(t1).unwrap();
        fs::write(&cur_obj, vec![b'c'; 64 * 1024]).unwrap();
        fs::File::options().write(true).open(&cur_obj).unwrap().set_modified(t2 + Duration::from_secs(1)).unwrap();

        let live_bytes = disk_usage(&gen1_dir) + disk_usage(&app_dir) - disk_usage(&old_obj);
        let cap = live_bytes + 32 * 1024;
        assert!(disk_usage(&gen1_dir) + disk_usage(&app_dir) > cap);

        let app_id = ArtifactId::Unit(UnitId {
            layout: layout::Layout::Split,
            package: "app".into(),
            hash: layout::UnitHash::parse("2222222222222222").unwrap(),
        });
        let run2 = RunEvidence {
            used: BTreeSet::from([app_id.clone()]),
            packages: BTreeMap::new(),
            lockfiles: BTreeSet::new(),
            started_at: t2,
        };
        let capped = Settings {
            retention: Retention { keep: NonZeroU64::new(8).unwrap(), max_bytes: Some(cap), drop_unused: false },
            dry_run: false,
        };
        let report = collect_profile(&profile, Some(&run2), capped).unwrap();

        // Removing the 192 KiB superseded object already brings the profile under `cap`, so `gen1`
        // must not be evicted.
        assert!(!old_obj.exists(), "superseded object should have been deleted");
        assert!(gen1_dir.is_dir(), "valid gen1 was evicted only because superseded objects were counted");
        assert!(report.removals.is_empty(), "expected no unit removals, got {:?}", report.removals);

        // And the cached size of `app` in state.json must not stay stuck at the bloated pre-deletion
        // size: a subsequent capped run must see its actual post-deletion size.
        let saved = State::load(&GcDir::of(&profile).state_file()).state;
        if let Some(cached) = saved.sizes.get(&app_id) {
            assert_eq!(cached.bytes, disk_usage(&app_dir), "state.sizes kept bloated pre-deletion size");
        }
    }

    #[test]
    fn busy_run_does_not_cache_mid_build_unit_sizes() {
        use std::num::NonZeroU64;
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("debug");
        fs::create_dir_all(&profile).unwrap();
        let lock_path = profile.join(".cargo-lock");
        fs::write(&lock_path, b"").unwrap();

        // Simulate Cargo holding `.cargo-lock` mid-build: `invoked.timestamp` exists, output does not yet.
        let cargo_lock = fs::File::options().read(true).write(true).open(&lock_path).unwrap();
        cargo_lock.lock().unwrap();
        let t0 = SystemTime::now() - Duration::from_secs(5);
        let unit_dir = profile.join("build/app/1111111111111111");
        fs::create_dir_all(unit_dir.join("fingerprint")).unwrap();
        fs::create_dir_all(unit_dir.join("out")).unwrap();
        fs::File::create(unit_dir.join("fingerprint/invoked.timestamp")).unwrap().set_modified(t0).unwrap();

        let capped = Settings {
            retention: Retention { keep: NonZeroU64::new(8).unwrap(), max_bytes: Some(1024), drop_unused: false },
            dry_run: false,
        };
        collect_profile(&profile, None, capped).unwrap();

        // Cargo finishes compiling and writes the 128 KiB rlib without changing `invoked.timestamp`.
        fs::write(unit_dir.join("out/libapp-1111111111111111.rlib"), vec![b'x'; 128 * 1024]).unwrap();
        drop(cargo_lock);

        let app_id = ArtifactId::Unit(UnitId {
            layout: layout::Layout::Split,
            package: "app".into(),
            hash: layout::UnitHash::parse("1111111111111111").unwrap(),
        });
        let saved = State::load(&GcDir::of(&profile).state_file()).state;
        if let Some(cached) = saved.sizes.get(&app_id) {
            assert_eq!(
                cached.bytes,
                disk_usage(&unit_dir),
                "busy run persisted partial mid-build size into state.sizes"
            );
        }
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
    #[test]
    fn backward_clock_skew_does_not_drop_fresh_cache_or_miss_superseded_objects() {
        use std::num::NonZeroU64;
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("debug");
        fs::create_dir_all(&profile).unwrap();
        fs::write(profile.join(".cargo-lock"), b"").unwrap();

        let app_dir = profile.join("build/app/1111111111111111");
        fs::create_dir_all(app_dir.join("fingerprint")).unwrap();
        fs::create_dir_all(app_dir.join("out")).unwrap();
        let ts = app_dir.join("fingerprint/invoked.timestamp");
        let t0 = SystemTime::now() - Duration::from_secs(30);
        fs::File::create(&ts).unwrap().set_modified(t0).unwrap();

        let app_id = ArtifactId::Unit(UnitId {
            layout: layout::Layout::Split,
            package: "app".into(),
            hash: layout::UnitHash::parse("1111111111111111").unwrap(),
        });
        let run1 = RunEvidence {
            used: BTreeSet::from([app_id.clone()]),
            packages: BTreeMap::new(),
            lockfiles: BTreeSet::new(),
            started_at: t0,
        };
        let settings = Settings {
            retention: Retention { keep: NonZeroU64::new(8).unwrap(), max_bytes: None, drop_unused: false },
            dry_run: false,
        };
        collect_profile(&profile, Some(&run1), settings).unwrap();

        // Simulate a backward NTP clock step: the saved `observed_at` is now 2 minutes ahead of
        // `SystemTime::now()`.
        let gc_dir = GcDir::of(&profile);
        let mut skewed = State::load(&gc_dir.state_file()).state;
        skewed.observed_at = Some(SystemTime::now() + Duration::from_secs(120));
        skewed.save(&gc_dir.state_file()).unwrap();

        // A wrapped build runs after the clock step: recompiles `app` (leaving a superseded
        // `.rcgu.o`) and writes a brand-new incremental cache.
        let started_at = SystemTime::now() - Duration::from_secs(2);
        let t_inv = SystemTime::now() - Duration::from_secs(1);
        fs::File::create(&ts).unwrap().set_modified(t_inv).unwrap();
        let old_obj = app_dir.join("out/app.cgu1.old1.rcgu.o");
        let cur_obj = app_dir.join("out/app.cgu1.cur1.rcgu.o");
        fs::write(&old_obj, b"old").unwrap();
        fs::File::options().write(true).open(&old_obj).unwrap().set_modified(t_inv - Duration::from_secs(5)).unwrap();
        fs::write(&cur_obj, b"cur").unwrap();
        fs::File::options()
            .write(true)
            .open(&cur_obj)
            .unwrap()
            .set_modified(t_inv + Duration::from_millis(50))
            .unwrap();

        let fresh_cache = profile.join("incremental/app-fresh1");
        fs::create_dir_all(&fresh_cache).unwrap();

        let run2 = RunEvidence {
            used: BTreeSet::from([app_id]),
            packages: BTreeMap::new(),
            lockfiles: BTreeSet::new(),
            started_at,
        };
        let drop_unused = Settings {
            retention: Retention { keep: NonZeroU64::new(8).unwrap(), max_bytes: None, drop_unused: true },
            dry_run: false,
        };
        collect_profile(&profile, Some(&run2), drop_unused).unwrap();

        assert!(
            fresh_cache.is_dir(),
            "fresh incremental cache written by this build was deleted after backward clock skew"
        );
        assert!(!old_obj.exists(), "superseded object was missed after backward clock skew");
        assert!(cur_obj.exists(), "current object must remain");
    }
    #[test]
    fn extra_caches_are_collected_in_the_same_run_when_aging_removes_units() {
        use std::num::NonZeroU64;
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("debug");
        fs::create_dir_all(&profile).unwrap();
        fs::write(profile.join(".cargo-lock"), b"").unwrap();
        let lockfile = dir.path().join("Cargo.lock");
        fs::write(&lockfile, "version = 4\n\n[[package]]\nname = \"foo\"\nversion = \"0.1.0\"\n").unwrap();

        let now = SystemTime::now();
        let t0 = now - Duration::from_secs(120);
        let t1 = now - Duration::from_secs(60);
        let t2 = now - Duration::from_secs(30);

        let write_unit = |hash: &str, hex: &str, mtime: SystemTime| {
            let fp = profile.join("build/foo").join(hash).join("fingerprint");
            fs::create_dir_all(&fp).unwrap();
            fs::write(fp.join("lib-foo"), hex).unwrap();
            fs::write(fp.join("lib-foo.json"), r#"{"rustc":7,"deps":[]}"#).unwrap();
            fs::File::create(fp.join("invoked.timestamp")).unwrap().set_modified(mtime).unwrap();
        };

        let u1_id = UnitId {
            layout: layout::Layout::Split,
            package: "foo".into(),
            hash: layout::UnitHash::parse("1111111111111111").unwrap(),
        };
        let u2_id = UnitId {
            layout: layout::Layout::Split,
            package: "foo".into(),
            hash: layout::UnitHash::parse("2222222222222222").unwrap(),
        };
        let foo_pkg = PackageVersion { name: "foo".into(), version: "0.1.0".into() };
        let keep8 = Settings {
            retention: Retention { keep: NonZeroU64::new(8).unwrap(), max_bytes: None, drop_unused: false },
            dry_run: false,
        };

        // Gen 1: u1 + older cache foo-c1
        write_unit("1111111111111111", "0100000000000000", t0);
        let c1 = profile.join("incremental/foo-c1");
        fs::create_dir_all(&c1).unwrap();
        fs::File::open(&c1).unwrap().set_modified(t0).unwrap();
        let run1 = RunEvidence {
            used: BTreeSet::from([ArtifactId::Unit(u1_id.clone()), ArtifactId::Incremental("foo-c1".into())]),
            packages: BTreeMap::from([(u1_id.clone(), foo_pkg.clone())]),
            lockfiles: BTreeSet::from([lockfile.clone()]),
            started_at: t0 + Duration::from_secs(1),
        };
        collect_profile(&profile, Some(&run1), keep8).unwrap();

        // Gen 2: u2 + newer cache foo-c2 (keeping foo-c1 stamped at gen 2 so only ExtraCache can remove it).
        // This warms `state.outdated_checked` for the current disk set.
        write_unit("2222222222222222", "0200000000000000", t1);
        let c2 = profile.join("incremental/foo-c2");
        fs::create_dir_all(&c2).unwrap();
        fs::File::open(&c2).unwrap().set_modified(t2).unwrap();
        let run2 = RunEvidence {
            used: BTreeSet::from([
                ArtifactId::Unit(u2_id.clone()),
                ArtifactId::Incremental("foo-c1".into()),
                ArtifactId::Incremental("foo-c2".into()),
            ]),
            packages: BTreeMap::from([(u2_id, foo_pkg)]),
            lockfiles: BTreeSet::from([lockfile]),
            started_at: t2 + Duration::from_secs(1),
        };
        collect_profile(&profile, Some(&run2), keep8).unwrap();

        // Standalone `--keep 1` ages out u1, leaving only 1 `foo` unit. `foo-c1` is now an extra
        // cache and must be removed in the same run rather than skipped by `outdated_checked`.
        let keep1 = Settings {
            retention: Retention { keep: NonZeroU64::new(1).unwrap(), max_bytes: None, drop_unused: false },
            dry_run: false,
        };
        collect_profile(&profile, None, keep1).unwrap();

        assert!(!profile.join("build/foo/1111111111111111").exists(), "u1 should have aged out");
        assert!(!c1.exists(), "extra cache foo-c1 was skipped by outdated_checked when u1 aged out");
        assert!(c2.is_dir(), "newer cache foo-c2 must remain");
    }

    #[test]
    fn outdated_checked_invalidates_when_a_unit_fingerprint_is_written_in_place() {
        use std::num::NonZeroU64;
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("debug");
        fs::create_dir_all(&profile).unwrap();
        fs::write(profile.join(".cargo-lock"), b"").unwrap();
        let lockfile = dir.path().join("Cargo.lock");
        fs::write(
            &lockfile,
            "version = 4\n\n[[package]]\nname = \"foo\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();

        let now = SystemTime::now();
        let t0 = now - Duration::from_secs(120);
        let t1 = now - Duration::from_secs(30);

        let foo_fp = profile.join("build/foo/1111111111111111/fingerprint");
        fs::create_dir_all(&foo_fp).unwrap();
        fs::write(foo_fp.join("lib-foo"), "0100000000000000").unwrap();
        fs::write(foo_fp.join("lib-foo.json"), r#"{"rustc":7,"deps":[]}"#).unwrap();
        fs::File::create(foo_fp.join("invoked.timestamp")).unwrap().set_modified(t0).unwrap();

        // `pending` has `invoked.timestamp` from an earlier failed build, but no `.json` yet.
        let pending_dir = profile.join("build/app/3333333333333333");
        let pending_fp = pending_dir.join("fingerprint");
        fs::create_dir_all(&pending_fp).unwrap();
        fs::File::create(pending_fp.join("invoked.timestamp")).unwrap().set_modified(t0).unwrap();

        let foo_id = UnitId {
            layout: layout::Layout::Split,
            package: "foo".into(),
            hash: layout::UnitHash::parse("1111111111111111").unwrap(),
        };
        let keep8 = Settings {
            retention: Retention { keep: NonZeroU64::new(8).unwrap(), max_bytes: None, drop_unused: false },
            dry_run: false,
        };
        let run = RunEvidence {
            used: BTreeSet::from([ArtifactId::Unit(foo_id.clone())]),
            packages: BTreeMap::from([(foo_id, PackageVersion { name: "foo".into(), version: "0.1.0".into() })]),
            lockfiles: BTreeSet::from([lockfile]),
            started_at: t0 + Duration::from_secs(1),
        };
        // Warms `state.outdated_checked` while `pending` has no `.json` yet.
        collect_profile(&profile, Some(&run), keep8).unwrap();

        // Now `pending`'s fingerprint is written in place with an outdated toolchain (`rustc: 999`)
        // and updated timestamp, without changing the set of UnitIds on disk.
        fs::write(pending_fp.join("bin-app"), "0300000000000000").unwrap();
        fs::write(pending_fp.join("bin-app.json"), r#"{"rustc":999,"deps":[]}"#).unwrap();
        fs::File::create(pending_fp.join("invoked.timestamp")).unwrap().set_modified(t1).unwrap();

        collect_profile(&profile, None, keep8).unwrap();
        assert!(
            !pending_dir.exists(),
            "in-place fingerprint update was ignored because outdated_checked digest omitted modified timestamps"
        );
    }
}
