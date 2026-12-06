//! Which artifacts recent generations used, and which to collect.
//!
//! This borrows the generational store from oxc_cache: every artifact carries a stamp, the
//! newest generation that used it, and collection drops what no recent generation used, then
//! the oldest generations while the store is over its size cap, never the newest generation.
//!
//! A generation here is an observed run that used a unit no earlier observed run used: one
//! with a new hash, or one adopted from disk. New unit hashes (a dependency bump, a feature or
//! flag change, a new toolchain) are what grow a build directory, so they are what ages
//! artifacts. Recompiling known units, or switching between
//! configurations the store already knows, never ages anything: those runs stamp what they
//! used with the current generation.
//!
//! Units the current dependencies moved on from are removed apart from this, whatever their
//! stamp: see [`crate::outdated`].
//!
//! The store is pure: callers say what is on disk and what a run used, and get back what to
//! remove. Removing too much is never incorrect, since Cargo rebuilds whatever is missing, but
//! it costs a rebuild, so the store guarantees:
//!
//! - without a size cap, an artifact used within the last `keep` generations is never planned;
//! - an artifact stamped with the current generation is never planned, even over the size cap;
//! - only artifacts the store has seen on disk are ever planned;
//! - an artifact any observed run used is never planned as unused.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

use serde::{Deserialize, Serialize};

/// A count of observed runs that introduced new units. Generation 0 means none yet.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Generation(u64);

impl Generation {
    pub fn get(self) -> u64 {
        self.0
    }

    fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }

    fn previous(self) -> Self {
        Self(self.0.saturating_sub(1))
    }

    /// How many generations ago `older` was, from `self`.
    fn since(self, older: Generation) -> u64 {
        self.0.saturating_sub(older.0)
    }
}

/// How long artifacts are kept after their last use, and how big a store may grow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retention {
    /// Artifacts no run of this many generations used are removed.
    pub keep: NonZeroU64,
    /// Past this many bytes, the oldest generations' artifacts are removed too.
    pub max_bytes: Option<u64>,
    /// Also remove artifacts no observed run has used, once there is a generation: what was
    /// built before the store started, and is not needed since.
    pub drop_unused: bool,
}

impl Default for Retention {
    fn default() -> Self {
        Self { keep: NonZeroU64::new(8).expect("8 is not zero"), max_bytes: None, drop_unused: false }
    }
}

/// What a run saw: every artifact on disk, and the ones it used.
#[derive(Debug, Clone)]
pub struct Observation<K> {
    pub present: BTreeSet<K>,
    pub used: BTreeSet<K>,
}

/// What observing a run did to the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Observed {
    /// Whether the run started a new generation.
    pub advanced: bool,
    /// Artifacts on disk the store had never seen, which the run did not use.
    pub adopted: usize,
}

/// Artifacts and the newest generation that used each one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Store<K> {
    generation: Generation,
    stamps: BTreeMap<K, Generation>,
    /// Adopted artifacts that no observed run has used since.
    unused: BTreeSet<K>,
}

impl<K> Default for Store<K> {
    fn default() -> Self {
        Self { generation: Generation::default(), stamps: BTreeMap::new(), unused: BTreeSet::new() }
    }
}

/// One artifact as persisted: its stamp, and whether any observed run used it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry<K> {
    pub key: K,
    pub stamp: Generation,
    pub ever_used: bool,
}

impl<K: Ord + Clone> Store<K> {
    /// Rebuilds a store from its parts, as persisted. Stamps newer than `generation` are
    /// clamped to it, so a store edited by hand cannot protect artifacts forever.
    pub fn from_parts(generation: Generation, entries: impl IntoIterator<Item = Entry<K>>) -> Self {
        let mut store = Self { generation, ..Self::default() };
        for Entry { key, stamp, ever_used } in entries {
            if !ever_used {
                store.unused.insert(key.clone());
            }
            store.stamps.insert(key, stamp.min(generation));
        }
        store
    }

    pub fn entries(&self) -> impl Iterator<Item = Entry<&K>> {
        self.stamps.iter().map(|(key, stamp)| Entry { key, stamp: *stamp, ever_used: !self.unused.contains(key) })
    }

    /// Whether any observed run used `key`.
    pub fn ever_used(&self, key: &K) -> bool {
        self.stamps.contains_key(key) && !self.unused.contains(key)
    }

    pub fn generation(&self) -> Generation {
        self.generation
    }

    fn stamps(&self) -> impl Iterator<Item = Stamped<'_, K>> {
        self.stamps.iter().map(|(key, stamp)| Stamped { key, stamp: *stamp })
    }

    pub fn stamp(&self, key: &K) -> Option<Generation> {
        self.stamps.get(key).copied()
    }

    /// Records a run. Artifacts gone from disk are forgotten; a used artifact no earlier run
    /// used, for which `advances` holds, starts a new generation; used artifacts are
    /// stamped with the current generation; and artifacts on disk the store had never seen,
    /// but the run did not use, are adopted as last used one generation before the current.
    pub fn observe(&mut self, observation: &Observation<K>, advances: impl Fn(&K) -> bool) -> Observed {
        let Observation { present, used } = observation;
        self.stamps.retain(|key, _| present.contains(key));
        self.unused.retain(|key| present.contains(key));

        let used: BTreeSet<&K> = used.intersection(present).collect();
        let advanced = used.iter().any(|key| !self.ever_used(key) && advances(key));
        if advanced {
            self.generation = self.generation.next();
        }

        let current = self.generation;
        let mut adopted = 0;
        for key in present {
            if used.contains(key) {
                self.stamps.insert(key.clone(), current);
                self.unused.remove(key);
            } else if !self.stamps.contains_key(key) {
                self.stamps.insert(key.clone(), current.previous());
                self.unused.insert(key.clone());
                adopted += 1;
            }
        }
        Observed { advanced, adopted }
    }

    /// The artifacts to remove under `retention`, oldest first. `size_of` is only asked for
    /// when there is a size cap.
    pub fn plan(&self, retention: Retention, size_of: impl Fn(&K) -> u64) -> Vec<K> {
        let current = self.generation;
        let mut by_age: Vec<Stamped<K>> = self.stamps().collect();
        by_age.sort_by_key(|stamped| stamped.stamp);

        // Adopted artifacts are stamped older than the current generation, so dropping the
        // unused never drops what the current generation used.
        let drop_unused = retention.drop_unused && current > Generation::default();
        let (mut remove, kept): (Vec<_>, Vec<_>) = by_age.into_iter().partition(|Stamped { key, stamp }| {
            current.since(*stamp) >= retention.keep.get() || (drop_unused && self.unused.contains(*key))
        });
        if let Some(max_bytes) = retention.max_bytes {
            remove.extend(oldest_generations_over(kept, current, max_bytes, size_of));
        }
        remove.into_iter().map(|stamped| stamped.key.clone()).collect()
    }

    /// Forgets artifacts that were removed from disk.
    pub fn forget<'a>(&mut self, keys: impl IntoIterator<Item = &'a K>)
    where
        K: 'a,
    {
        for key in keys {
            self.stamps.remove(key);
            self.unused.remove(key);
        }
    }
}

/// An artifact and the generation that last used it.
struct Stamped<'a, K> {
    key: &'a K,
    stamp: Generation,
}

/// From `kept`, sorted oldest first, the whole generations to drop, oldest first, until the
/// rest fits in `max_bytes`. The current generation is never dropped.
fn oldest_generations_over<K>(
    kept: Vec<Stamped<'_, K>>,
    current: Generation,
    max_bytes: u64,
    size_of: impl Fn(&K) -> u64,
) -> Vec<Stamped<'_, K>> {
    let mut total: u64 = kept.iter().map(|stamped| size_of(stamped.key)).sum();
    let mut dropped = Vec::new();
    let mut rest = kept.into_iter().peekable();
    while total > max_bytes {
        let Some(oldest) = rest.peek().map(|stamped| stamped.stamp) else { break };
        if oldest >= current {
            break;
        }
        while let Some(stamped) = rest.next_if(|stamped| stamped.stamp == oldest) {
            total = total.saturating_sub(size_of(stamped.key));
            dropped.push(stamped);
        }
    }
    dropped
}

#[cfg(test)]
mod tests {
    use super::*;
    use quickcheck::{Arbitrary, Gen, QuickCheck};

    fn retention(keep: u64) -> Retention {
        Retention { keep: NonZeroU64::new(keep).unwrap(), ..Retention::default() }
    }

    fn observation(present: &[u8], used: &[u8]) -> Observation<u8> {
        Observation { present: present.iter().copied().collect(), used: used.iter().copied().collect() }
    }

    fn always(_: &u8) -> bool {
        true
    }

    #[test]
    fn a_run_that_uses_new_units_starts_a_generation() {
        let mut store = Store::default();
        let observed = store.observe(&observation(&[1, 2], &[1, 2]), always);
        assert_eq!(observed, Observed { advanced: true, adopted: 0 });
        assert_eq!(store.generation(), Generation(1));
        assert_eq!(store.stamp(&1), Some(Generation(1)));
    }

    #[test]
    fn rebuilding_or_switching_between_known_units_does_not_age_anything() {
        let mut store = Store::default();
        store.observe(&observation(&[1, 2], &[1]), always);
        store.observe(&observation(&[1, 2, 3], &[3]), always);
        assert_eq!(store.generation(), Generation(2));
        for _ in 0..100 {
            store.observe(&observation(&[1, 2, 3], &[1]), always);
            store.observe(&observation(&[1, 2, 3], &[3]), always);
        }
        assert_eq!(store.generation(), Generation(2));
        assert_eq!(store.plan(retention(1), |_| 0), vec![2]);
    }

    #[test]
    fn artifacts_that_do_not_advance_never_start_a_generation() {
        let mut store = Store::default();
        let observed = store.observe(&observation(&[200], &[200]), |key| *key < 100);
        assert!(!observed.advanced);
        assert_eq!(store.generation(), Generation(0));
    }

    #[test]
    fn artifacts_found_on_disk_are_adopted_as_older_than_the_run() {
        let mut store = Store::default();
        let observed = store.observe(&observation(&[1, 2, 3], &[1]), always);
        assert_eq!(observed.adopted, 2);
        assert_eq!(store.plan(retention(1), |_| 0), vec![2, 3]);
        assert!(store.plan(retention(2), |_| 0).is_empty());
        // Using an adopted artifact for the first time starts a generation too.
        assert!(store.observe(&observation(&[1, 2, 3], &[2]), always).advanced);
        assert!(!store.observe(&observation(&[1, 2, 3], &[1, 2]), always).advanced);
    }

    #[test]
    fn an_unused_artifact_is_collected_after_keep_generations() {
        let mut store = Store::default();
        store.observe(&observation(&[0], &[0]), always);
        for next in 1..=3u8 {
            assert!(store.plan(retention(3), |_| 0).is_empty(), "kept at generation {next}");
            let present: Vec<u8> = (0..=next).collect();
            store.observe(&observation(&present, &[next]), always);
        }
        assert_eq!(store.plan(retention(3), |_| 0), vec![0]);
    }

    #[test]
    fn artifacts_gone_from_disk_are_forgotten() {
        let mut store = Store::default();
        store.observe(&observation(&[1, 2], &[1, 2]), always);
        store.observe(&observation(&[1], &[]), always);
        assert_eq!(store.stamp(&2), None);
        // Back on disk and used again, it is new: a new generation.
        assert!(store.observe(&observation(&[1, 2], &[2]), always).advanced);
    }

    #[test]
    fn used_but_absent_artifacts_are_ignored() {
        let mut store = Store::default();
        let observed = store.observe(&observation(&[], &[1]), always);
        assert!(!observed.advanced);
        assert_eq!(store.stamp(&1), None);
    }

    #[test]
    fn over_the_cap_drops_whole_oldest_generations_but_never_the_current() {
        let mut store = Store::default();
        store.observe(&observation(&[1, 2], &[1, 2]), always);
        store.observe(&observation(&[1, 2, 3], &[3]), always);
        store.observe(&observation(&[1, 2, 3, 4], &[4]), always);
        let capped = Retention { max_bytes: Some(15), ..retention(100) };
        // 10 bytes each: generation 1 (keys 1, 2) goes, then generation 2 (key 3).
        assert_eq!(store.plan(capped, |_| 10), vec![1, 2, 3]);
        let tiny = Retention { max_bytes: Some(0), ..retention(100) };
        assert_eq!(store.plan(tiny, |_| 10), vec![1, 2, 3]);
    }

    #[test]
    fn stamps_from_the_future_are_clamped() {
        let store = Store::from_parts(Generation(3), [Entry { key: 1u8, stamp: Generation(9), ever_used: true }]);
        assert_eq!(store.stamp(&1), Some(Generation(3)));
    }

    #[test]
    fn dropping_unused_removes_what_no_run_used_whatever_its_age() {
        let unused = Retention { drop_unused: true, ..retention(100) };
        let mut store = Store::default();
        // Before any generation, nothing counts as unused yet.
        store.observe(&observation(&[1, 2, 3], &[]), always);
        assert!(store.plan(unused, |_| 0).is_empty());
        store.observe(&observation(&[1, 2, 3], &[1]), always);
        store.observe(&observation(&[1, 2, 3, 4], &[4]), always);
        store.observe(&observation(&[1, 2, 3, 4], &[2]), always);
        assert_eq!(store.plan(unused, |_| 0), vec![3]);
        assert!(store.ever_used(&2) && !store.ever_used(&3));
        let restored = Store::from_parts(
            store.generation(),
            store.entries().map(|e| Entry { key: *e.key, stamp: e.stamp, ever_used: e.ever_used }),
        );
        assert_eq!(restored, store);
    }

    /// One run in a property test: what is on disk, what the run used, and the retention it
    /// collects with. Keys are small so runs share them.
    #[derive(Debug, Clone)]
    struct Run {
        present: BTreeSet<u8>,
        used: BTreeSet<u8>,
        keep: NonZeroU64,
        max_bytes: Option<u64>,
        drop_unused: bool,
    }

    impl Arbitrary for Run {
        fn arbitrary(g: &mut Gen) -> Self {
            let key = |g: &mut Gen| u8::arbitrary(g) % 24;
            let present: BTreeSet<u8> = (0..usize::arbitrary(g) % 16).map(|_| key(g)).collect();
            // Mostly present keys, sometimes ones that are not on disk.
            let mut used = BTreeSet::new();
            for _ in 0..usize::arbitrary(g) % 8 {
                let k = key(g);
                if present.contains(&k) || bool::arbitrary(g) {
                    used.insert(k);
                }
            }
            Self {
                present,
                used,
                keep: NonZeroU64::new(1 + u64::arbitrary(g) % 6).unwrap(),
                max_bytes: bool::arbitrary(g).then(|| u64::arbitrary(g) % 200),
                drop_unused: bool::arbitrary(g),
            }
        }
    }

    fn size_of(key: &u8) -> u64 {
        u64::from(*key) + 1
    }

    /// For any sequence of runs, each removing what the store plans: nothing used within the
    /// last `keep` generations or stamped with the current one is planned, only known keys
    /// are planned, and a generation starts exactly when a run uses a key it had never seen.
    #[test]
    fn retention_holds_for_any_sequence_of_runs() {
        fn property(runs: Vec<Run>) -> bool {
            let mut store = Store::default();
            let mut last_used: BTreeMap<u8, Generation> = BTreeMap::new();
            let mut ever_used: BTreeSet<u8> = BTreeSet::new();
            let mut on_disk: BTreeSet<u8>;
            for run in runs {
                // What is on disk is whatever this run found; removed keys come back only
                // when a run finds them again, as a rebuild would.
                on_disk = run.present.clone();
                let observation = Observation { present: on_disk.clone(), used: run.used.clone() };
                let unseen_use = run.used.iter().any(|k| on_disk.contains(k) && !ever_used.contains(k));
                let before = store.generation();
                let observed = store.observe(&observation, always);
                if observed.advanced != unseen_use || (store.generation() != before) != unseen_use {
                    return false;
                }
                for key in run.used.iter().filter(|k| on_disk.contains(k)) {
                    last_used.insert(*key, store.generation());
                    ever_used.insert(*key);
                }
                last_used.retain(|key, _| on_disk.contains(key));
                ever_used.retain(|key| on_disk.contains(key));

                let retention = Retention { keep: run.keep, max_bytes: run.max_bytes, drop_unused: run.drop_unused };
                let plan = store.plan(retention, size_of);
                for key in &plan {
                    let Some(stamp) = store.stamp(key) else { return false };
                    if stamp == store.generation() {
                        return false;
                    }
                    let recently_used =
                        last_used.get(key).is_some_and(|used| store.generation().since(*used) < run.keep.get());
                    if recently_used && run.max_bytes.is_none() {
                        return false;
                    }
                    let too_old = store.generation().since(stamp) >= run.keep.get();
                    if !too_old
                        && run.max_bytes.is_none()
                        && (ever_used.contains(key) || store.generation() == Generation(0))
                    {
                        return false;
                    }
                }
                store.forget(&plan);
                for key in &plan {
                    on_disk.remove(key);
                    last_used.remove(key);
                    ever_used.remove(key);
                }
            }
            true
        }
        QuickCheck::new().tests(2000).quickcheck(property as fn(Vec<Run>) -> bool);
    }

    /// Under a size cap, what is kept fits, unless only the current generation is left.
    #[test]
    fn the_size_cap_holds_unless_only_the_current_generation_is_left() {
        fn property(runs: Vec<Run>, max_bytes: u64) -> bool {
            let max_bytes = max_bytes % 300;
            let mut store = Store::default();
            for run in runs {
                let observation = Observation { present: run.present, used: run.used };
                store.observe(&observation, always);
            }
            let retention =
                Retention { keep: NonZeroU64::new(1000).unwrap(), max_bytes: Some(max_bytes), drop_unused: false };
            let plan: BTreeSet<u8> = store.plan(retention, size_of).into_iter().collect();
            let kept: Vec<Stamped<u8>> = store.stamps().filter(|stamped| !plan.contains(stamped.key)).collect();
            let total: u64 = kept.iter().map(|stamped| size_of(stamped.key)).sum();
            total <= max_bytes || kept.iter().all(|stamped| stamped.stamp == store.generation())
        }
        QuickCheck::new().tests(2000).quickcheck(property as fn(Vec<Run>, u64) -> bool);
    }

    /// Random runs of the store as `gc.rs` makes them: observe, plan, forget what was removed.
    /// No run's plan removes what it used. With `CARGO_GC_SPOCK_TRACES` set, each run is also
    /// written there for `spock trace specs/store.spock <file> --model traced`, which checks
    /// every step against the spec's; in its model, artifact `a` takes `a + 1` bytes, and only 0
    /// starts no generation.
    #[test]
    fn the_store_follows_its_spec() {
        use std::io::Write;

        const ARTIFACTS: u8 = 4;
        const GENERATIONS: u64 = 5;
        let traces = std::env::var_os("CARGO_GC_SPOCK_TRACES").map(std::path::PathBuf::from);
        if let Some(dir) = &traces {
            std::fs::create_dir_all(dir).unwrap();
        }
        let retention = Retention { keep: NonZeroU64::new(3).unwrap(), max_bytes: Some(5), drop_unused: true };
        let size_of = |artifact: &u8| u64::from(*artifact) + 1;
        let starts_generation = |artifact: &u8| *artifact != 0;
        let mut random = Gen::new(64);
        let subset = |random: &mut Gen, of: &BTreeSet<u8>| -> BTreeSet<u8> {
            of.iter().copied().filter(|_| bool::arbitrary(random)).collect()
        };
        let all: BTreeSet<u8> = (0..ARTIFACTS).collect();
        for n in 0..200 {
            let mut store = Store::default();
            let state = |store: &Store<u8>, planned: &[u8]| {
                serde_json::json!({
                    "generation": store.generation.get(),
                    "stamps": store.stamps.iter().map(|(key, stamp)| (key, stamp.get())).collect::<Vec<_>>(),
                    "unused": store.unused,
                    "planned": planned,
                })
            };
            let mut lines = vec![serde_json::json!({ "state": state(&store, &[]) })];
            for _ in 0..12 {
                let present = subset(&mut random, &all);
                let used = subset(&mut random, &present);
                store.observe(&Observation { present: present.clone(), used: used.clone() }, starts_generation);
                let planned = store.plan(retention, size_of);
                assert!(
                    planned.iter().all(|artifact| !used.contains(artifact)),
                    "{planned:?} removes what {used:?} used"
                );
                store.forget(&planned);
                lines.push(serde_json::json!({
                    "action": "run",
                    "args": [present, used],
                    "state": state(&store, &planned),
                }));
                if store.generation.get() >= GENERATIONS {
                    break;
                }
            }
            if let Some(dir) = &traces {
                let mut file = std::fs::File::create(dir.join(format!("store-{n:03}.jsonl"))).unwrap();
                for line in lines {
                    writeln!(file, "{line}").unwrap();
                }
            }
        }
    }
}
