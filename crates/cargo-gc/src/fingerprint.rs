//! What Cargo wrote in a unit's fingerprint directory about how it was built.
//!
//! Next to `invoked.timestamp`, Cargo keeps `<name>`, the unit's fingerprint hash as 16 hex
//! digits of its little-endian bytes, and `<name>.json`, the fingerprint itself: among other
//! things a hash of the rustc that built the unit (`rustc`), and the units it was built on,
//! each `[package id hash, name, public, fingerprint hash]` (`deps`; older Cargo leaves out
//! `public`). `<name>` is `[test-|doc-|run-]<kind>-<target>`.
//!
//! None of this is promised to stay. What cannot be read is not known, which never makes
//! a unit outdated.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::layout::{self, Layout, UnitId};
use crate::outdated;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Fingerprint {
    pub hash: Option<u64>,
    pub rustc: Option<u64>,
    pub deps: Vec<u64>,
    /// The crate rustc compiles the unit's target as.
    pub krate: Option<String>,
}

/// Where `unit`'s fingerprint is in `profile`.
pub fn dir(profile: &Path, unit: &UnitId) -> PathBuf {
    match unit.layout {
        Layout::Split => profile.join("build").join(&unit.package).join(unit.hash.as_str()).join("fingerprint"),
        Layout::Flat => profile.join(".fingerprint").join(format!("{}-{}", unit.package, unit.hash.as_str())),
    }
}

/// The fingerprints of `units`, read on a few threads.
pub fn read_all(profile: &Path, units: &[UnitId]) -> BTreeMap<UnitId, Fingerprint> {
    let read = layout::parallel_map(units, |unit| read(&dir(profile, unit)));
    units.iter().cloned().zip(read).collect()
}

pub fn read(dir: &Path) -> Fingerprint {
    let Ok(entries) = layout::entries(dir) else { return Fingerprint::default() };
    let mut names: Vec<String> = entries
        .iter()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter_map(|entry| entry.file_name().to_str().map(str::to_owned))
        .collect();
    names.sort();
    let Some(name) = names.iter().find(|name| names.contains(&format!("{name}.json"))) else {
        return Fingerprint::default();
    };
    let hash = fs::read_to_string(dir.join(name)).ok().and_then(|text| parse_hash(text.trim()));
    let json: Option<Value> =
        fs::read(dir.join(format!("{name}.json"))).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok());
    let rustc = json.as_ref().and_then(|json| json.get("rustc")?.as_u64());
    let deps = json
        .as_ref()
        .and_then(|json| json.get("deps")?.as_array())
        .map(|deps| deps.iter().filter_map(|dep| dep.as_array()?.last()?.as_u64()).collect())
        .unwrap_or_default();
    Fingerprint { hash, rustc, deps, krate: outdated::crate_of_fingerprint_file(name) }
}

/// A fingerprint hash as Cargo writes it: the hex of its little-endian bytes.
fn parse_hash(text: &str) -> Option<u64> {
    if text.len() != 16 || !text.is_ascii() {
        return None;
    }
    let mut bytes = [0u8; 8];
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(u64::from_le_bytes(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dependency_names_its_unit_by_the_hash_in_its_fingerprint_file() {
        let dir = tempfile::tempdir().unwrap();
        let dep = dir.path().join("itoa");
        fs::create_dir_all(&dep).unwrap();
        fs::write(dep.join("lib-itoa"), "af75fa5db2ddafd7").unwrap();
        fs::write(dep.join("lib-itoa.json"), r#"{"rustc":7,"features":"[]","deps":[]}"#).unwrap();
        fs::write(dep.join("invoked.timestamp"), "").unwrap();
        let app = dir.path().join("app");
        fs::create_dir_all(&app).unwrap();
        fs::write(app.join("test-lib-app"), "0100000000000000").unwrap();
        let deps = r#"{"rustc":7,"deps":[[5037372466785579007,"itoa",false,15541884597229483439],[1,"old",2]]}"#;
        fs::write(app.join("test-lib-app.json"), deps).unwrap();

        let itoa = read(&dep);
        assert_eq!(itoa.hash, Some(15541884597229483439));
        assert_eq!((itoa.rustc, itoa.krate.as_deref()), (Some(7), Some("itoa")));
        let app = read(&app);
        assert_eq!(app.deps, [15541884597229483439, 2]);
        assert_eq!((app.hash, app.krate.as_deref()), (Some(1), Some("app")));
        assert_eq!(read(&dir.path().join("missing")), Fingerprint::default());
    }
}
