//! cargo-gc: generational garbage collection for Cargo build directories.
//!
//! `cargo gc build` runs `cargo build`, reads from Cargo's log which units the build
//! consulted, and removes the units, and incremental caches, that no recent generation used.
//! See the README for how generations are counted and what is kept.

mod cargo_log;
mod cli;
mod config;
mod fingerprint;
mod gc;
mod layout;
mod lockfile;
mod objects;
mod outdated;
mod report;
mod state;
mod store;
mod wrapper;

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::ffi::OsString;
use std::io;
use std::path::PathBuf;
use std::process::{Command, Stdio, exit};
use std::time::SystemTime;

use serde::Deserialize;

use crate::cli::{Options, Parsed};
use crate::gc::{RunEvidence, Settings};
use crate::layout::{ArtifactId, UnitId};
use crate::outdated::PackageVersion;
use crate::report::{Printer, Verbosity};
use crate::store::Retention;
use crate::wrapper::CargoRun;

fn main() {
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    let invocation = match cli::parse(args, |key| env::var(key).ok()) {
        Ok(Parsed::Help) => {
            print!("{}", cli::HELP);
            return;
        }
        Ok(Parsed::Version) => {
            println!("cargo-gc {}", cli::RELEASE);
            return;
        }
        Ok(Parsed::Run(invocation)) => invocation,
        Err(err) => {
            eprintln!("error: {err}\n\nRun `cargo gc --help` for usage.");
            exit(1);
        }
    };
    let retention = configured_retention(&invocation.options);
    match invocation.command {
        Some(command) => run_and_collect(&command, invocation.options, retention),
        None => collect_workspace(invocation.options, retention),
    }
}

/// The retention to collect with: what flags and the environment set, then what Cargo's
/// config files set, then the defaults. An error when a config file could not be read: what
/// it sets is not known, so nothing is collected.
fn configured_retention(options: &Options) -> Result<Retention, String> {
    let cwd = env::current_dir().map_err(|err| format!("could not find the current directory: {err}"))?;
    let home = config::cargo_home(&cwd, env::var_os("CARGO_HOME").map(PathBuf::from), env::home_dir());
    match config::read(&config::files(&cwd, home.as_deref())) {
        Ok(found) => {
            for key in &found.unknown {
                Printer::new(Verbosity::Quiet)
                    .warn(&format!("unknown setting {key}; cargo-gc reads gc.keep and gc.max-size"));
            }
            Ok(options.retention.or(found.settings).retention(options.drop_unused))
        }
        Err(config::Error::Invalid(message)) => {
            eprintln!("error: {message}\n\nRun `cargo gc --help` for usage.");
            exit(1);
        }
        Err(config::Error::Unreadable(message)) => Err(format!("could not read Cargo's config: {message}")),
    }
}

/// Runs the Cargo command, collects the profile directories it used, and exits like it.
fn run_and_collect(command: &[OsString], options: Options, retention: Result<Retention, String>) -> ! {
    let run = match wrapper::run(command) {
        Ok(run) => run,
        Err(err) => {
            eprintln!("error: cargo-gc could not run cargo: {err}");
            exit(101);
        }
    };
    if !run.was_interrupted() {
        let verbosity = if options.verbose { Verbosity::Verbose } else { Verbosity::Quiet };
        let printer = Printer::new(verbosity);
        match retention {
            Ok(retention) => collect_used(&run, command, Settings { retention, dry_run: options.dry_run }, &printer),
            Err(message) => printer.warn(&format!("{message}; nothing collected")),
        }
    }
    wrapper::exit_like(run.status)
}

fn collect_used(run: &CargoRun, command: &[OsString], settings: Settings, printer: &Printer) {
    let mut used_by_profile: BTreeMap<PathBuf, BTreeSet<ArtifactId>> = BTreeMap::new();
    let mut packages: BTreeMap<UnitId, PackageVersion> = BTreeMap::new();
    for logged in &run.units {
        if let Some(layout::FingerprintOwner { profile, unit }) = layout::unit_of_fingerprint(&logged.fingerprint) {
            if let Some(package) = &logged.package {
                packages.insert(unit.clone(), package.version.clone());
            }
            used_by_profile.entry(profile).or_default().insert(ArtifactId::Unit(unit));
        }
    }
    let lockfiles = lockfile::above(run.units.iter().filter_map(|logged| logged.package.as_ref()?.dir.clone()));
    if used_by_profile.is_empty() {
        if !run.units.is_empty() {
            printer.warn("this Cargo lays out its build directory in a way cargo-gc does not know; nothing collected");
        } else if run.status.success() && builds_units(command) && wrote_units_since(run.started_at) {
            printer.warn("Cargo built units its log did not name, so nothing was collected; this Cargo logs them in a way cargo-gc does not know");
        }
    }
    for (profile, used) in used_by_profile {
        // The programs `cargo run` and `cargo test` start write to the stderr Cargo logs to, so a
        // logged path names a profile directory only if Cargo builds there, as its lock shows.
        if !layout::is_profile_dir(&profile) {
            continue;
        }
        let used_packages = used
            .iter()
            .filter_map(|artifact| match artifact {
                ArtifactId::Unit(unit) => Some((unit.clone(), packages.get(unit)?.clone())),
                ArtifactId::Incremental(_) => None,
            })
            .collect();
        let evidence =
            RunEvidence { used, packages: used_packages, lockfiles: lockfiles.clone(), started_at: run.started_at };
        match gc::collect_profile(&profile, Some(&evidence), settings) {
            Ok(report) => printer.report(&report),
            Err(err) => printer.warn(&format!("could not collect {}: {err}", profile.display())),
        }
    }
}

/// Whether Cargo wrote any unit in the workspace's build directory since `since`. A build
/// whose log names no units either built none, as `cargo build` does in a package that has
/// only examples, or logged them in a way cargo-gc does not know: only the second writes
/// units. Yes when the build directory cannot be read, so that the warning still shows.
fn wrote_units_since(since: SystemTime) -> bool {
    // Cargo already printed what it had to say about the manifests.
    let Ok(build_dir) = build_directory(Stdio::null()) else { return true };
    let Ok(profiles) = layout::profile_dirs(&build_dir) else { return true };
    profiles.iter().any(|profile| {
        layout::scan(profile).map_or(true, |artifacts| {
            artifacts.iter().any(|artifact| artifact.modified.is_some_and(|modified| modified >= since))
        })
    })
}

/// Whether `command` is one of Cargo's own that always plans a build.
fn builds_units(command: &[OsString]) -> bool {
    const BUILDING: [&str; 13] =
        ["build", "b", "check", "c", "test", "t", "bench", "run", "r", "doc", "d", "rustc", "rustdoc"];
    command
        .iter()
        .find(|arg| !arg.as_encoded_bytes().starts_with(b"+"))
        .is_some_and(|arg| BUILDING.iter().any(|b| arg == b))
}

/// Collects every profile directory in the current workspace's build directory.
fn collect_workspace(options: Options, retention: Result<Retention, String>) -> ! {
    let verbosity = if options.verbose { Verbosity::Verbose } else { Verbosity::Summary };
    let printer = Printer::new(verbosity);
    let settings = match retention {
        Ok(retention) => Settings { retention, dry_run: options.dry_run },
        Err(message) => {
            eprintln!("error: cargo-gc {message}");
            exit(101);
        }
    };
    let build_dir = match build_directory(Stdio::inherit()) {
        Ok(dir) => dir,
        Err(err) => {
            eprintln!("error: cargo-gc could not find the build directory: {err}");
            exit(101);
        }
    };
    let profiles = match layout::profile_dirs(&build_dir) {
        Ok(profiles) => profiles,
        Err(err) => {
            eprintln!("error: cargo-gc could not read {}: {err}", build_dir.display());
            exit(101);
        }
    };
    if profiles.is_empty() {
        eprintln!("{:>12} nothing built in {}", "Clean", build_dir.display());
    }
    let mut failed = false;
    for profile in profiles {
        match gc::collect_profile(&profile, None, settings) {
            Ok(report) => printer.report(&report),
            Err(err) => {
                printer.warn(&format!("could not collect {}: {err}", profile.display()));
                failed = true;
            }
        }
    }
    exit(i32::from(failed))
}

/// The workspace's build directory, as `cargo metadata` reports it, with its warnings sent
/// to `stderr`.
fn build_directory(stderr: Stdio) -> io::Result<PathBuf> {
    #[derive(Deserialize)]
    struct Metadata {
        target_directory: PathBuf,
        /// Reported by Cargo versions with a separate `build.build-dir`.
        build_directory: Option<PathBuf>,
    }
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let output = Command::new(cargo)
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .stdin(Stdio::null())
        .stderr(stderr)
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other("`cargo metadata` failed"));
    }
    let metadata: Metadata = serde_json::from_slice(&output.stdout).map_err(io::Error::other)?;
    Ok(metadata.build_directory.unwrap_or(metadata.target_directory))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn building_commands_are_recognized() {
        let args = |list: &[&str]| list.iter().map(OsString::from).collect::<Vec<_>>();
        assert!(builds_units(&args(&["build", "--release"])));
        assert!(builds_units(&args(&["+nightly", "t"])));
        assert!(!builds_units(&args(&["fmt"])));
        assert!(!builds_units(&args(&["nextest", "run"])));
    }
}
