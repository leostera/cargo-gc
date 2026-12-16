//! Units the current dependencies can no longer use, and incremental caches no unit left can.
//!
//! A unit is outdated when it was built from a package version no current `Cargo.lock`
//! lists, or by a toolchain no current build uses, or when a unit it was built on is
//! outdated. Cargo builds against what the lock file says, so those units are only ever used
//! again if an old lock file comes back, as when switching back to a branch with other
//! dependencies, and then they are rebuilt. They are what grows a build directory as a
//! project's dependencies move on: every bump leaves the bumped crates and everything built
//! on them behind, workspace crates and their incremental caches included.
//!
//! What is known about a unit comes from Cargo: its package version from the log line of a
//! run that used it, its toolchain and the units it was built on from its fingerprint. What
//! is not known never makes a unit outdated, and a unit the current run used never is.
//!
//! rustc names an incremental cache after its crate, with an id that cannot be mapped back
//! to a unit, and every unit compiled incrementally has its own. So of the caches of a
//! crate, as many are kept as units with that crate name stay, the most recently written:
//! the caches of outdated units go with them. A wrong guess, which takes another crate with
//! the same name, costs one compile without the cache.

use std::collections::{BTreeMap, BTreeSet};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

/// A package version, as `Cargo.lock` and Cargo's log name it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PackageVersion {
    pub name: String,
    pub version: String,
}

/// What is known about one unit.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnitFacts {
    pub package: Option<PackageVersion>,
    /// Its fingerprint hash, which the units built on it list.
    pub fingerprint: Option<u64>,
    /// A hash of the rustc that built it.
    pub rustc: Option<u64>,
    /// The fingerprint hashes of the units it was built on.
    pub deps: Vec<u64>,
}

/// The package versions and toolchains current builds use. `None` is not known, which
/// makes nothing outdated.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct Current {
    pub packages: Option<BTreeSet<PackageVersion>>,
    pub rustc: Option<BTreeSet<u64>>,
}

impl Current {
    /// Whether the unit itself, regardless of what it was built on, cannot be used.
    fn rules_out(&self, facts: &UnitFacts) -> bool {
        let old_package = match (&self.packages, &facts.package) {
            (Some(current), Some(package)) => !current.contains(package),
            _ => false,
        };
        let old_rustc = match (&self.rustc, facts.rustc) {
            (Some(current), Some(rustc)) => !current.contains(&rustc),
            _ => false,
        };
        old_package || old_rustc
    }
}

/// Outdated units ordered for crash-safe removal: dependents before the dependencies that
/// caused them to be outdated, plus the outdated dependents of each unit.
#[derive(Debug, Clone, Default)]
pub struct OutdatedPlan<K> {
    pub order: Vec<K>,
    pub dependents: BTreeMap<K, Vec<K>>,
}

/// The outdated units among `units`, except those in `protected`.
#[cfg(test)]
pub fn outdated<K: Ord + Clone>(
    units: &BTreeMap<K, UnitFacts>,
    current: &Current,
    protected: &BTreeSet<K>,
) -> BTreeSet<K> {
    outdated_ordered(units, current, protected).order.into_iter().collect()
}

/// The outdated units among `units`, except those in `protected`, ordered dependents-first
/// so a crash or partial failure mid-removal never deletes a root witness ahead of the units
/// built on it.
pub fn outdated_ordered<K: Ord + Clone>(
    units: &BTreeMap<K, UnitFacts>,
    current: &Current,
    protected: &BTreeSet<K>,
) -> OutdatedPlan<K> {
    // Who was built on whom, by fingerprint: a dependency's fingerprint names its unit.
    let mut by_fingerprint: BTreeMap<u64, Vec<&K>> = BTreeMap::new();
    for (key, facts) in units {
        if let Some(fingerprint) = facts.fingerprint {
            by_fingerprint.entry(fingerprint).or_default().push(key);
        }
    }
    let mut dependents: BTreeMap<&K, Vec<&K>> = BTreeMap::new();
    for (key, facts) in units {
        for dep in &facts.deps {
            for dep_key in by_fingerprint.get(dep).into_iter().flatten() {
                dependents.entry(*dep_key).or_default().push(key);
            }
        }
    }

    let mut found: BTreeSet<&K> = units.iter().filter(|(_, facts)| current.rules_out(facts)).map(|(k, _)| k).collect();
    let mut pending: Vec<&K> = found.iter().copied().collect();
    while let Some(key) = pending.pop() {
        for dependent in dependents.get(key).into_iter().flatten() {
            if found.insert(*dependent) {
                pending.push(*dependent);
            }
        }
    }
    let removable: BTreeSet<&K> = found.into_iter().filter(|key| !protected.contains(*key)).collect();

    // Reverse topological order over `removable`: emit units with no unemitted outdated
    // dependents first (leaves -> roots).
    let mut dep_of: BTreeMap<&K, BTreeSet<&K>> = BTreeMap::new();
    let mut rev_deps: BTreeMap<&K, BTreeSet<&K>> = BTreeMap::new();
    for &key in &removable {
        for &dependent in dependents.get(key).into_iter().flatten() {
            if dependent != key && removable.contains(dependent) {
                rev_deps.entry(key).or_default().insert(dependent);
                dep_of.entry(dependent).or_default().insert(key);
            }
        }
    }
    let mut remaining_dependents: BTreeMap<&K, usize> =
        removable.iter().map(|&k| (k, rev_deps.get(k).map_or(0, BTreeSet::len))).collect();
    let mut ready: BTreeSet<&K> =
        remaining_dependents.iter().filter_map(|(&k, &count)| (count == 0).then_some(k)).collect();
    let mut order = Vec::with_capacity(removable.len());
    let mut emitted: BTreeSet<&K> = BTreeSet::new();
    while let Some(key) = ready.pop_first() {
        emitted.insert(key);
        order.push(key.clone());
        for &dep in dep_of.get(key).into_iter().flatten() {
            if let Some(count) = remaining_dependents.get_mut(dep) {
                *count -= 1;
                if *count == 0 {
                    ready.insert(dep);
                }
            }
        }
    }
    // Any remaining nodes are part of a synthetic cycle in corrupted fingerprints.
    for key in removable {
        if !emitted.contains(key) {
            order.push(key.clone());
        }
    }
    let dependents = rev_deps.into_iter().map(|(k, deps)| (k.clone(), deps.into_iter().cloned().collect())).collect();
    OutdatedPlan { order, dependents }
}

/// An incremental cache on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cache<K> {
    pub key: K,
    /// Its directory name, `<crate>-<id>`.
    pub name: String,
    pub modified: Option<SystemTime>,
}

/// The crate an incremental cache is for, from its directory name.
pub fn cache_crate(name: &str) -> Option<&str> {
    let (krate, id) = name.rsplit_once('-')?;
    (!krate.is_empty() && !id.is_empty()).then_some(krate)
}

/// The caches beyond the most recent `units_left[crate]` of each crate, except protected
/// ones. A cache without a crate name or a time is kept.
pub fn extra_caches<K: Ord + Clone>(
    caches: &[Cache<K>],
    units_left: &BTreeMap<String, usize>,
    protected: &BTreeSet<K>,
) -> BTreeSet<K> {
    let mut by_crate: BTreeMap<&str, Vec<(SystemTime, &K)>> = BTreeMap::new();
    for cache in caches {
        if let (Some(krate), Some(modified)) = (cache_crate(&cache.name), cache.modified) {
            by_crate.entry(krate).or_default().push((modified, &cache.key));
        }
    }
    let mut extra = BTreeSet::new();
    for (krate, mut caches) in by_crate {
        let keep = units_left.get(krate).copied().unwrap_or(0);
        caches.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
        for (_, key) in caches.into_iter().skip(keep) {
            if !protected.contains(key) {
                extra.insert(key.clone());
            }
        }
    }
    extra
}

/// The crate rustc compiles a unit's target as, from its fingerprint file's name:
/// `[test-|doc-|run-]<kind>-<target>`, with `-` in the target's name as `_`.
pub fn crate_of_fingerprint_file(name: &str) -> Option<String> {
    let name = ["test-", "doc-", "run-"].iter().find_map(|flavor| name.strip_prefix(flavor)).unwrap_or(name);
    let target = ["lib-", "bin-", "integration-test-", "example-", "bench-", "build-script-"]
        .iter()
        .find_map(|kind| name.strip_prefix(kind))?;
    (!target.is_empty()).then(|| target.replace('-', "_"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use quickcheck::{Arbitrary, Gen, quickcheck};
    use std::time::Duration;

    fn package(name: &str, version: &str) -> PackageVersion {
        PackageVersion { name: name.into(), version: version.into() }
    }

    fn facts(package: Option<PackageVersion>, fingerprint: u64, rustc: u64, deps: &[u64]) -> UnitFacts {
        UnitFacts { package, fingerprint: Some(fingerprint), rustc: Some(rustc), deps: deps.to_vec() }
    }

    #[test]
    fn a_bump_outdates_the_old_version_and_everything_built_on_it() {
        // app 1 -> lib 2 -> itoa 1.0.18, and app 11 -> lib 12 -> itoa 1.0.19 after the bump;
        // memchr 30 is unaffected, and a test 40 of the old lib goes with it.
        let units = BTreeMap::from([
            ("itoa-old", facts(Some(package("itoa", "1.0.18")), 3, 7, &[])),
            ("lib-old", facts(Some(package("lib", "0.1.0")), 2, 7, &[3])),
            ("app-old", facts(Some(package("app", "0.1.0")), 1, 7, &[2])),
            ("test-old", facts(None, 40, 7, &[2, 30])),
            ("itoa-new", facts(Some(package("itoa", "1.0.19")), 13, 7, &[])),
            ("lib-new", facts(Some(package("lib", "0.1.0")), 12, 7, &[13])),
            ("app-new", facts(Some(package("app", "0.1.0")), 11, 7, &[12])),
            ("memchr", facts(Some(package("memchr", "2.7.0")), 30, 7, &[])),
        ]);
        let lock = BTreeSet::from([
            package("itoa", "1.0.19"),
            package("lib", "0.1.0"),
            package("app", "0.1.0"),
            package("memchr", "2.7.0"),
        ]);
        let current = Current { packages: Some(lock), rustc: Some(BTreeSet::from([7])) };
        let found = outdated(&units, &current, &BTreeSet::new());
        assert_eq!(found, BTreeSet::from(["itoa-old", "lib-old", "app-old", "test-old"]));
        // The units the run used are never outdated, but still outdate what was built on them.
        let found = outdated(&units, &current, &BTreeSet::from(["lib-old"]));
        assert_eq!(found, BTreeSet::from(["itoa-old", "app-old", "test-old"]));
    }

    #[test]
    fn another_toolchain_outdates_what_it_built() {
        let units = BTreeMap::from([("stable", facts(None, 1, 7, &[])), ("nightly", facts(None, 2, 8, &[]))]);
        let current = Current { packages: None, rustc: Some(BTreeSet::from([7])) };
        assert_eq!(outdated(&units, &current, &BTreeSet::new()), BTreeSet::from(["nightly"]));
        assert!(outdated(&units, &Current::default(), &BTreeSet::new()).is_empty());
    }

    #[test]
    fn fingerprint_files_name_the_crate() {
        for (file, krate) in [
            ("lib-nu_command", "nu_command"),
            ("test-lib-app", "app"),
            ("bin-cargo-gc", "cargo_gc"),
            ("test-integration-test-cargo_gc", "cargo_gc"),
            ("build-script-build-script-build", "build_script_build"),
            ("run-build-script-build-script-build", "build_script_build"),
            ("doc-lib-serde", "serde"),
            ("example-demo", "demo"),
            ("bench-speed", "speed"),
        ] {
            assert_eq!(crate_of_fingerprint_file(file).as_deref(), Some(krate), "{file}");
        }
        for other in ["invoked.timestamp", "lib-", "dep-lib-app", "output-lib-app"] {
            assert_eq!(crate_of_fingerprint_file(other), None, "{other}");
        }
    }

    fn at(seconds: u64) -> Option<SystemTime> {
        Some(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds))
    }

    #[test]
    fn a_crate_keeps_as_many_caches_as_units_left_newest_first() {
        let cache = |key: &'static str, name: &str, modified| Cache { key, name: name.into(), modified };
        let caches = [
            cache("a-old", "app-1aaa", at(1)),
            cache("a-check", "app-2bbb", at(5)),
            cache("a-new", "app-3ccc", at(9)),
            cache("gone", "removed-4ddd", at(9)),
            cache("odd", "nodash", at(1)),
            cache("untimed", "app-5eee", None),
        ];
        let left = BTreeMap::from([("app".to_owned(), 2)]);
        assert_eq!(extra_caches(&caches, &left, &BTreeSet::new()), BTreeSet::from(["a-old", "gone"]));
        assert_eq!(extra_caches(&caches, &left, &BTreeSet::from(["a-old"])), BTreeSet::from(["gone"]));
    }

    /// The closure, computed the slow way: until nothing changes, a unit is outdated if it is
    /// ruled out or any of its deps is the fingerprint of an outdated unit.
    fn reference(units: &BTreeMap<u8, UnitFacts>, current: &Current, protected: &BTreeSet<u8>) -> BTreeSet<u8> {
        let mut found: BTreeSet<u8> = BTreeSet::new();
        loop {
            let before = found.len();
            for (key, facts) in units {
                let on_outdated = facts
                    .deps
                    .iter()
                    .any(|dep| units.iter().any(|(other, f)| f.fingerprint == Some(*dep) && found.contains(other)));
                if current.rules_out(facts) || on_outdated {
                    found.insert(*key);
                }
            }
            if found.len() == before {
                break;
            }
        }
        found.difference(protected).copied().collect()
    }

    #[derive(Debug, Clone)]
    struct Graph {
        units: BTreeMap<u8, UnitFacts>,
        current: Current,
        protected: BTreeSet<u8>,
    }

    impl Arbitrary for Graph {
        fn arbitrary(g: &mut Gen) -> Self {
            let small = |g: &mut Gen, n: u64| u64::arbitrary(g) % n;
            let maybe = |g: &mut Gen| bool::arbitrary(g);
            let mut units = BTreeMap::new();
            for key in 0..(u8::arbitrary(g) % 12) {
                let package = maybe(g).then(|| package("p", &small(g, 4).to_string()));
                let deps = (0..small(g, 3)).map(|_| small(g, 14)).collect();
                let fingerprint = maybe(g).then(|| small(g, 14));
                let rustc = maybe(g).then(|| small(g, 3));
                units.insert(key, UnitFacts { package, fingerprint, rustc, deps });
            }
            let current = Current {
                packages: maybe(g).then(|| (0..4).filter(|_| maybe(g)).map(|v| package("p", &v.to_string())).collect()),
                rustc: maybe(g).then(|| (0..3).filter(|_| maybe(g)).collect()),
            };
            let protected = units.keys().copied().filter(|_| u8::arbitrary(g) % 4 == 0).collect();
            Graph { units, current, protected }
        }
    }

    #[derive(Debug, Clone)]
    struct Caches {
        caches: Vec<Cache<u8>>,
        left: BTreeMap<String, usize>,
        protected: BTreeSet<u8>,
    }

    impl Arbitrary for Caches {
        fn arbitrary(g: &mut Gen) -> Self {
            let crates = ["a", "b", "c"];
            let caches: Vec<Cache<u8>> = (0..(u8::arbitrary(g) % 10))
                .map(|key| Cache {
                    key,
                    name: format!("{}-{key}", g.choose(&crates).unwrap()),
                    modified: bool::arbitrary(g).then(|| at(u64::arbitrary(g) % 5).unwrap()),
                })
                .collect();
            let left = crates.iter().map(|c| ((*c).to_owned(), usize::arbitrary(g) % 4)).collect();
            let protected = caches.iter().map(|c| c.key).filter(|_| u8::arbitrary(g) % 4 == 0).collect();
            Caches { caches, left, protected }
        }
    }

    quickcheck! {
        /// Exactly what is ruled out, or built on something outdated, except what is protected.
        fn outdated_is_the_closure_of_what_is_ruled_out(graph: Graph) -> bool {
            outdated(&graph.units, &graph.current, &graph.protected) == reference(&graph.units, &graph.current, &graph.protected)
        }

        /// Not knowing what is current outdates nothing.
        fn nothing_is_outdated_without_knowing_what_is_current(graph: Graph) -> bool {
            outdated(&graph.units, &Current::default(), &BTreeSet::new()).is_empty()
        }

        /// Each crate keeps its most recent caches, as many as its units left, and protected
        /// and untimed ones; only those beyond go.
        fn caches_beyond_the_units_left_go_oldest_first(case: Caches) -> bool {
            let extra = extra_caches(&case.caches, &case.left, &case.protected);
            case.caches.iter().all(|cache| {
                let krate = cache_crate(&cache.name).unwrap();
                let newer_or_kept = case.caches.iter().filter(|other| {
                    cache_crate(&other.name) == Some(krate)
                        && other.modified.is_some()
                        && (other.modified, std::cmp::Reverse(other.key)) > (cache.modified, std::cmp::Reverse(cache.key))
                }).count();
                let should_go = cache.modified.is_some()
                    && !case.protected.contains(&cache.key)
                    && newer_or_kept >= case.left[krate];
                extra.contains(&cache.key) == should_go
            })
        }
    }
}
