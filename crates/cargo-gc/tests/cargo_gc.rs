//! cargo-gc against real Cargo builds of a small workspace: an `app` binary that depends on a
//! `dep` library, whose `extra` feature changes both units' hashes.
//!
//! Tests use the Cargo that runs them, or `CARGO_GC_TEST_CARGO`, to check another version
//! (and so the other build directory layout), for example:
//! `CARGO_GC_TEST_CARGO=$(rustup which --toolchain 1.99.1 cargo) cargo test`.

#[cfg(unix)]
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Project {
    dir: tempfile::TempDir,
}

impl Project {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let project = Self { dir };
        project.write("Cargo.toml", "[workspace]\nmembers = [\"app\", \"dep\"]\nresolver = \"2\"\n");
        project.write(
            "app/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\ndep = { path = \"../dep\" }\n\n[features]\nextra = [\"dep/extra\"]\n",
        );
        project.write("app/src/main.rs", "fn main() {\n    println!(\"{}\", dep::value());\n}\n");
        project.write(
            "dep/Cargo.toml",
            "[package]\nname = \"dep\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[features]\nextra = []\n",
        );
        project
            .write("dep/src/lib.rs", "pub fn value() -> u32 {\n    if cfg!(feature = \"extra\") { 2 } else { 1 }\n}\n");
        project
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn write(&self, relative: &str, content: &str) {
        let path = self.path().join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn profile(&self) -> PathBuf {
        self.path().join("target/debug")
    }

    fn command(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut command = Command::new(program);
        // Its own Cargo home, so settings in the person's ~/.cargo/config.toml, such as
        // `[gc] keep = 2`, do not reach the tests, as the environment variables below do not.
        command
            .current_dir(self.path())
            .env("CARGO_HOME", self.path().join("cargo-home"))
            .env("CARGO", cargo())
            .env("CARGO_TARGET_DIR", self.path().join("target"))
            .env("CARGO_TERM_COLOR", "never")
            .env_remove("CARGO_BUILD_BUILD_DIR")
            .env_remove("CARGO_LOG")
            .env_remove("CARGO_GC_KEEP")
            .env_remove("CARGO_GC_MAX_SIZE")
            .env_remove("RUSTFLAGS");
        command
    }

    fn cargo_gc(&self, args: &[&str]) -> Run {
        Run(self.command(env!("CARGO_BIN_EXE_cargo-gc")).arg("gc").args(args).output().unwrap())
    }

    fn cargo(&self, args: &[&str]) -> Run {
        Run(self.command(cargo()).args(args).output().unwrap())
    }

    /// How many compiled units of `package` are on disk, in either layout: Cargo 1.100 also
    /// makes a directory with an empty `out/` for each doc test, which has no fingerprint.
    fn units(&self, package: &str) -> usize {
        let is_hash = |name: &str| name.len() == 16 && name.bytes().all(|b| b.is_ascii_hexdigit());
        let names = |dir: PathBuf| -> Vec<String> {
            fs::read_dir(dir)
                .map(|entries| entries.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
                .unwrap_or_default()
        };
        let package_dir = self.profile().join("build").join(package);
        let split = names(package_dir.clone())
            .into_iter()
            .filter(|name| is_hash(name) && package_dir.join(name).join("fingerprint").is_dir())
            .count();
        let flat = names(self.profile().join(".fingerprint"))
            .into_iter()
            .filter(|name| name.strip_prefix(package).and_then(|rest| rest.strip_prefix('-')).is_some_and(is_hash))
            .count();
        split + flat
    }
}

#[cfg(unix)]
impl Project {
    /// The rustc invocations whose object files each unit holds, by unit: object files are
    /// `<crate>[-<hash>].<cgu>.<invocation>.rcgu.o`, in a unit's `out/` or the shared `deps/`.
    fn object_invocations(&self) -> BTreeMap<String, BTreeSet<String>> {
        let mut units: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut add = |unit: String, name: &str| {
            let Some(stem) = name.strip_suffix(".rcgu.o") else { return };
            let Some((_, invocation)) = stem.rsplit_once('.') else { return };
            units.entry(unit).or_default().insert(invocation.to_owned());
        };
        let files = |dir: PathBuf| -> Vec<String> {
            fs::read_dir(dir)
                .map(|entries| entries.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
                .unwrap_or_default()
        };
        for package in files(self.profile().join("build")) {
            for hash in files(self.profile().join("build").join(&package)) {
                for name in files(self.profile().join("build").join(&package).join(&hash).join("out")) {
                    add(format!("{package}/{hash}"), &name);
                }
            }
        }
        for name in files(self.profile().join("deps")) {
            let unit = name.split('.').next().unwrap_or_default().to_owned();
            add(unit, &name);
        }
        units
    }
}

impl Project {
    /// How many incremental compilation caches `krate` has.
    fn incremental_caches(&self, krate: &str) -> usize {
        fs::read_dir(self.profile().join("incremental"))
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|entry| {
                        let name = entry.file_name().to_string_lossy().into_owned();
                        name.rsplit_once('-').is_some_and(|(prefix, _)| prefix == krate)
                    })
                    .count()
            })
            .unwrap_or(0)
    }
}

fn cargo() -> PathBuf {
    std::env::var_os("CARGO_GC_TEST_CARGO")
        .or_else(|| std::env::var_os("CARGO"))
        .unwrap_or_else(|| "cargo".into())
        .into()
}

struct Run(Output);

impl Run {
    fn stderr(&self) -> String {
        String::from_utf8_lossy(&self.0.stderr).into_owned()
    }

    fn stdout(&self) -> String {
        String::from_utf8_lossy(&self.0.stdout).into_owned()
    }

    fn ok(self) -> Self {
        assert!(self.0.status.success(), "failed: {}\n{}", self.0.status, self.stderr());
        self
    }
}

#[test]
fn units_no_recent_generation_used_are_collected() {
    let project = Project::new();
    project.cargo_gc(&["--keep", "1", "build"]).ok();
    assert_eq!(project.units("dep"), 1);

    // New hashes for both crates: a new generation, after which the old units are stale.
    let run = project.cargo_gc(&["--keep", "1", "build", "--features", "extra"]).ok();
    assert!(run.stderr().contains("Collected"), "{}", run.stderr());
    assert_eq!(project.units("dep"), 1);
    assert_eq!(project.units("app"), 1);

    // What the last build used is all still there.
    let rebuild = project.cargo(&["build", "--features", "extra"]).ok();
    assert!(!rebuild.stderr().contains("Compiling"), "{}", rebuild.stderr());
}

#[test]
fn switching_between_known_configurations_ages_nothing() {
    let project = Project::new();
    project.cargo_gc(&["build"]).ok();
    project.cargo_gc(&["build", "--features", "extra"]).ok();
    for _ in 0..3 {
        project.cargo_gc(&["--keep", "1", "build"]).ok();
        project.cargo_gc(&["--keep", "1", "build", "--features", "extra"]).ok();
    }
    assert_eq!(project.units("dep"), 2);
    let status = project.cargo_gc(&["--dry-run", "--keep", "2"]).ok();
    assert!(status.stderr().contains("generation 2"), "{}", status.stderr());
}

#[test]
fn cargo_output_is_unchanged_and_the_log_never_shows() {
    let project = Project::new();
    let run = project.cargo_gc(&["run"]).ok();
    let stderr = run.stderr();
    assert!(stderr.contains("Compiling dep"), "{stderr}");
    for leak in ["fingerprint", "Caused by", "DEBUG", " INFO "] {
        assert!(!stderr.contains(leak), "{leak:?} leaked:\n{stderr}");
    }
    assert_eq!(run.stdout(), "1\n");
}

#[test]
fn a_cargo_log_the_person_asked_for_is_shown() {
    let project = Project::new();
    let run = Run(project
        .command(env!("CARGO_BIN_EXE_cargo-gc"))
        .args(["gc", "build"])
        .env("CARGO_LOG", "cargo::compiler::fingerprint=info")
        .output()
        .unwrap())
    .ok();
    assert!(run.stderr().contains("fingerprint"), "{}", run.stderr());
}

// dioxus's workspace root is a package with only examples: `cargo build` there compiles
// nothing, which is not a Cargo whose log cargo-gc cannot read. Units of earlier builds are
// on disk, as they would be.
#[test]
fn a_build_that_compiles_nothing_warns_about_nothing() {
    let project = Project::new();
    project.cargo_gc(&["build"]).ok();
    project.write(
        "Cargo.toml",
        "[package]\nname = \"examples-only\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
    );
    project.write("examples/hello.rs", "fn main() {}\n");
    for _ in 0..2 {
        let run = project.cargo_gc(&["build"]).ok();
        assert!(!run.stderr().contains("cargo-gc"), "{}", run.stderr());
    }
}

/// A Cargo whose log cargo-gc cannot read: one that drops `CARGO_LOG`, so its log names no
/// units, though it builds them.
#[cfg(unix)]
#[test]
fn a_cargo_whose_log_names_no_units_is_warned_about_and_nothing_is_removed() {
    use std::os::unix::fs::PermissionsExt;
    let project = Project::new();
    project.cargo_gc(&["build"]).ok();
    project.cargo_gc(&["build", "--features", "app/extra"]).ok();
    let units = project.units("dep");
    let silent = project.path().join("silent-cargo");
    fs::write(&silent, format!("#!/bin/sh\nunset CARGO_LOG\nexec '{}' \"$@\"\n", cargo().display())).unwrap();
    fs::set_permissions(&silent, fs::Permissions::from_mode(0o755)).unwrap();
    project.write("dep/src/lib.rs", "pub fn value() -> u32 {\n    3\n}\n");
    let run = Run(project
        .command(env!("CARGO_BIN_EXE_cargo-gc"))
        .env("CARGO", &silent)
        .args(["gc", "--keep", "1", "build"])
        .output()
        .unwrap())
    .ok();
    assert!(run.stderr().contains("warning: cargo-gc: Cargo built units its log did not name"), "{}", run.stderr());
    // With --keep 1, a log naming the units would have collected the `extra` build of dep.
    assert_eq!(project.units("dep"), units, "nothing removed");
}

#[test]
fn cargo_failures_exit_the_same_way() {
    let project = Project::new();
    project.write("dep/src/lib.rs", "pub fn value() -> u32 { nope }\n");
    let run = project.cargo_gc(&["build"]);
    assert_eq!(run.0.status.code(), Some(101), "{}", run.stderr());
    assert!(run.stderr().contains("error"), "{}", run.stderr());
}

#[test]
fn nothing_is_removed_while_cargo_holds_the_build_directory() {
    let project = Project::new();
    project.cargo_gc(&["build"]).ok();
    project.cargo_gc(&["build", "--features", "extra"]).ok();
    assert_eq!(project.units("dep"), 2);

    let lock = File::options().read(true).write(true).open(project.profile().join(".cargo-lock")).unwrap();
    lock.lock().unwrap();
    let busy = project.cargo_gc(&["--keep", "1"]).ok();
    assert!(busy.stderr().contains("Skipped"), "{}", busy.stderr());
    assert_eq!(project.units("dep"), 2);

    drop(lock);
    let collected = project.cargo_gc(&["--keep", "1"]).ok();
    assert!(collected.stderr().contains("Collected"), "{}", collected.stderr());
    assert_eq!(project.units("dep"), 1);
}

#[test]
fn a_dry_run_changes_nothing() {
    let project = Project::new();
    project.cargo_gc(&["build"]).ok();
    project.cargo_gc(&["build", "--features", "extra"]).ok();
    let state = project.profile().join(".cargo-gc/state.json");
    let before = fs::read(&state).unwrap();

    let dry = project.cargo_gc(&["--dry-run", "--keep", "1"]).ok();
    assert!(dry.stderr().contains("Would remove dep-"), "{}", dry.stderr());
    assert_eq!(project.units("dep"), 2);
    assert_eq!(fs::read(&state).unwrap(), before);
}

#[test]
fn builds_outside_cargo_gc_count_as_use_when_they_write_units() {
    let project = Project::new();
    project.cargo_gc(&["build"]).ok();
    // Plain Cargo builds new units; cargo-gc sees them written since it last looked.
    project.cargo(&["build", "--features", "extra"]).ok();
    project.cargo_gc(&["--keep", "1"]).ok();
    assert_eq!(project.units("dep"), 1);
    let rebuild = project.cargo(&["build", "--features", "extra"]).ok();
    assert!(!rebuild.stderr().contains("Compiling"), "{}", rebuild.stderr());
}

#[test]
fn a_size_cap_drops_the_oldest_generations_first() {
    let project = Project::new();
    project.cargo_gc(&["build"]).ok();
    project.cargo_gc(&["build", "--features", "extra"]).ok();
    let run = project.cargo_gc(&["--max-size", "1", "--keep", "100"]).ok();
    assert!(run.stderr().contains("Collected"), "{}", run.stderr());
    // The newest generation stays, whatever the cap.
    let rebuild = project.cargo(&["build", "--features", "extra"]).ok();
    assert!(!rebuild.stderr().contains("Compiling"), "{}", rebuild.stderr());
}

impl Project {
    /// Runs `cargo gc` in `dir`, relative to the project, with `env` set.
    fn cargo_gc_in(&self, dir: &str, env: &[(&str, &str)], args: &[&str]) -> Run {
        let mut command = self.command(env!("CARGO_BIN_EXE_cargo-gc"));
        command.current_dir(self.path().join(dir)).envs(env.iter().copied());
        Run(command.arg("gc").args(args).output().unwrap())
    }
}

#[test]
fn a_cargo_config_file_sets_what_flags_and_the_environment_do_not() {
    let project = Project::new();
    project.write(".cargo/config.toml", "[gc]\nkeep = 1\n");
    // From a member's directory, as Cargo reads config files above it.
    project.cargo_gc_in("app", &[], &["build"]).ok();
    project.cargo_gc_in("app", &[], &["build", "--features", "extra"]).ok();
    assert_eq!(project.units("dep"), 1);

    // Each build below starts a generation, rebuilding what the last one removed, so keeping
    // one generation leaves one unit of `dep`, and keeping 8 leaves both.
    // A flag overrides the environment:
    project.cargo_gc_in(".", &[("CARGO_GC_KEEP", "8")], &["--keep", "1", "build"]).ok();
    assert_eq!(project.units("dep"), 1);
    // and the environment overrides the file.
    project.cargo_gc_in(".", &[("CARGO_GC_KEEP", "8")], &["build", "--features", "extra"]).ok();
    assert_eq!(project.units("dep"), 2);
}

#[test]
fn a_setting_cargo_gc_cannot_use_stops_it_before_cargo_runs() {
    let project = Project::new();
    project.write(".cargo/config.toml", "[gc]\nkeep = 0\n");
    let run = project.cargo_gc(&["build"]);
    assert_eq!(run.0.status.code(), Some(1), "{}", run.stderr());
    assert!(run.stderr().contains("gc.keep takes a number of generations"), "{}", run.stderr());
    assert!(!project.profile().exists());
}

#[test]
fn unknown_settings_are_warned_about_and_unreadable_files_collect_nothing() {
    let project = Project::new();
    project.write(".cargo/config.toml", "[gc]\nmax_size = \"1G\"\n");
    let run = project.cargo_gc(&["build"]).ok();
    assert!(run.stderr().contains("unknown setting gc.max_size in "), "{}", run.stderr());

    project.cargo_gc(&["--keep", "1", "build", "--features", "extra"]).ok();
    project.write(".cargo/config.toml", "[gc\n");
    let run = project.cargo_gc(&["--keep", "1", "build"]);
    assert!(run.stderr().contains("nothing collected"), "{}", run.stderr());
    // Cargo reports the file too, and fails.
    assert!(!run.0.status.success());
}

#[test]
fn unused_removes_what_no_tracked_command_used_and_nothing_else() {
    let project = Project::new();
    // Built before cargo-gc: two configurations.
    project.cargo(&["build"]).ok();
    project.cargo(&["build", "--features", "extra"]).ok();
    assert_eq!(project.units("dep"), 2);

    // Before any tracked command, nothing counts as unused.
    project.cargo_gc(&["--unused"]).ok();
    assert_eq!(project.units("dep"), 2);

    project.cargo_gc(&["build"]).ok();
    let run = project.cargo_gc(&["--unused", "-v"]).ok();
    assert!(run.stderr().contains("never used since tracked"), "{}", run.stderr());
    assert_eq!(project.units("dep"), 1);
    let rebuild = project.cargo(&["build"]).ok();
    assert!(!rebuild.stderr().contains("Compiling"), "{}", rebuild.stderr());
}

/// In a terminal, Cargo's stderr goes through a pseudo-terminal: Cargo still sees a terminal,
/// so it colors its output, and the log lines are still removed.
#[cfg(unix)]
#[test]
fn in_a_terminal_cargo_still_colors_its_output() {
    use std::io::Read;
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::process::Stdio;

    let project = Project::new();
    let (mut primary, mut secondary) = (-1, -1);
    // SAFETY: valid pointers; a null name, termios and size are allowed.
    let opened = unsafe {
        libc::openpty(&mut primary, &mut secondary, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut())
    };
    assert_eq!(opened, 0, "openpty failed");
    // SAFETY: openpty returned two open descriptors that nothing else owns.
    let (primary, secondary) = unsafe { (File::from_raw_fd(primary), OwnedFd::from_raw_fd(secondary)) };

    let mut command = project.command(env!("CARGO_BIN_EXE_cargo-gc"));
    command.args(["gc", "build"]).env_remove("CARGO_TERM_COLOR").stderr(Stdio::from(secondary));
    let mut child = command.spawn().unwrap();
    drop(command);
    let reader = std::thread::spawn(move || {
        let mut primary = primary;
        let mut out = Vec::new();
        let mut buffer = [0u8; 4096];
        // Reading fails with EIO once nothing has the secondary side open.
        while let Ok(read @ 1..) = primary.read(&mut buffer) {
            out.extend_from_slice(&buffer[..read]);
        }
        String::from_utf8_lossy(&out).into_owned()
    });
    assert!(child.wait().unwrap().success());
    let stderr = reader.join().unwrap();
    assert!(stderr.contains("\x1b["), "no colors: {stderr:?}");
    assert!(stderr.contains("Compiling"), "{stderr:?}");
    for leak in ["fingerprint", "Caused by", "DEBUG"] {
        assert!(!stderr.contains(leak), "{leak:?} leaked: {stderr:?}");
    }
}

/// With incremental compilation and `split-debuginfo=unpacked`, both macOS's defaults for debug
/// builds, every recompile leaves the previous invocation's object files in the unit. cargo gc removes those, keeps the
/// current ones, and the program still builds and runs.
#[cfg(unix)]
#[test]
fn object_files_of_earlier_compiles_are_collected() {
    let project = Project::new();
    let unpacked = |program: PathBuf, args: &[&str]| {
        Run(project
            .command(program)
            .args(args)
            .env("CARGO_PROFILE_DEV_SPLIT_DEBUGINFO", "unpacked")
            .env("CARGO_INCREMENTAL", "1")
            .output()
            .unwrap())
    };
    let gc = || PathBuf::from(env!("CARGO_BIN_EXE_cargo-gc"));
    unpacked(cargo(), &["build"]).ok();
    project.write("app/src/main.rs", "fn main() {\n    println!(\"{}\", dep::value() * 10);\n}\n");
    project.write("dep/src/lib.rs", "pub fn value() -> u32 {\n    if cfg!(feature = \"extra\") { 3 } else { 4 }\n}\n");
    unpacked(cargo(), &["build"]).ok();
    let before = project.object_invocations();
    let accumulated = before.values().filter(|invocations| invocations.len() > 1).count();
    if accumulated == 0 {
        // rustc deletes earlier objects on this platform, or names them all alike.
        if cfg!(target_os = "macos") {
            panic!("macOS rustc should leave earlier objects: {before:?}");
        }
        return;
    }

    let dry = unpacked(gc(), &["gc", "--dry-run"]).ok();
    assert!(dry.stderr().contains("superseded object file"), "{}", dry.stderr());
    assert_eq!(project.object_invocations(), before);

    let collected = unpacked(gc(), &["gc", "build"]).ok();
    assert!(collected.stderr().contains("superseded object file"), "{}", collected.stderr());
    let after = project.object_invocations();
    assert_eq!(after.keys().collect::<Vec<_>>(), before.keys().collect::<Vec<_>>(), "a unit lost all its objects");
    for (unit, invocations) in &after {
        assert_eq!(invocations.len(), 1, "{unit} still has objects of {invocations:?}");
        assert!(before[unit].contains(invocations.iter().next().unwrap()));
    }

    let run = unpacked(gc(), &["gc", "run"]).ok();
    assert_eq!(run.stdout(), "40\n");
    assert!(!run.stderr().contains("Compiling"), "collecting objects made Cargo rebuild:\n{}", run.stderr());

    // Through cargo gc, a run looks in the units it compiled again.
    project.write("app/src/main.rs", "fn main() {\n    println!(\"{}\", dep::value() * 100);\n}\n");
    let rebuilt = unpacked(gc(), &["gc", "build"]).ok();
    assert!(rebuilt.stderr().contains("superseded object file"), "{}", rebuilt.stderr());
    for (unit, invocations) in project.object_invocations() {
        assert_eq!(invocations.len(), 1, "{unit} still has objects of {invocations:?}");
    }
}

/// A dependency's new version outdates its old one, everything built on it, and their
/// incremental caches, on the first build after it, at the default `--keep`. What the bump
/// did not touch stays, even if only another command uses it.
#[test]
fn a_dependency_bump_collects_what_was_built_from_the_old_version() {
    let project = Project::new();
    project.write("Cargo.toml", "[workspace]\nmembers = [\"app\", \"dep\", \"util\"]\nresolver = \"2\"\n");
    project.write("util/Cargo.toml", "[package]\nname = \"util\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    project.write("util/src/lib.rs", "pub fn helper() -> u32 {\n    7\n}\n");
    let app = fs::read_to_string(project.path().join("app/Cargo.toml")).unwrap();
    project.write("app/Cargo.toml", &format!("{app}\n[dev-dependencies]\nutil = {{ path = \"../util\" }}\n"));
    let incremental = |args: &[&str]| {
        Run(project
            .command(env!("CARGO_BIN_EXE_cargo-gc"))
            .arg("gc")
            .args(args)
            .env("CARGO_INCREMENTAL", "1")
            .output()
            .unwrap())
    };
    incremental(&["test", "--no-run"]).ok();
    incremental(&["build"]).ok();
    let before = (project.units("dep"), project.units("app"), project.incremental_caches("dep"));
    let util = project.units("util");

    let dep = fs::read_to_string(project.path().join("dep/Cargo.toml")).unwrap();
    project.write("dep/Cargo.toml", &dep.replace("version = \"0.1.0\"", "version = \"0.2.0\""));
    let bumped = incremental(&["build"]).ok();
    assert!(bumped.stderr().contains("Compiling dep v0.2.0"), "{}", bumped.stderr());

    // Only the new dep and the app built on it are left; the units `cargo test` built from
    // the old dep went too, and util's, which the bump did not touch, stayed.
    let after = (project.units("dep"), project.units("app"), project.incremental_caches("dep"));
    assert_eq!(after.0, 1, "dep units, before the bump {before:?}:\n{}", bumped.stderr());
    assert_eq!(after.1, 1, "app units, before the bump {before:?}:\n{}", bumped.stderr());
    assert!(after.2 <= 1, "dep's incremental caches, before the bump {before:?}:\n{}", bumped.stderr());
    assert_eq!(project.units("util"), util, "util's units, untouched by the bump");

    let run = incremental(&["run"]).ok();
    assert_eq!(run.stdout(), "1\n");
    assert!(!run.stderr().contains("Compiling"), "collecting made Cargo rebuild:\n{}", run.stderr());
}

/// Programs `cargo gc run` and `cargo gc test` start write to the stderr Cargo's log is read
/// from, so a line one prints can name any directory: only Cargo's own are collected (#1).
#[test]
fn a_directory_a_program_names_in_its_output_is_left_alone() {
    let project = Project::new();
    let elsewhere = project.path().join("elsewhere");
    project.write("elsewhere/incremental/notes-2024/draft.md", "draft\n");
    project.write("elsewhere/build/thesis/fedcba9876543210/chapter2.tex", "two\n");
    let fingerprint = elsewhere.join("build/thesis/0123456789abcdef/fingerprint/lib-thesis");
    project.write(
        "app/src/main.rs",
        &format!(
            "fn main() {{\n    eprintln!(\"   0.1s DEBUG prepare_target{{{{force=false}}}}: cargo::compiler::fingerprint: fingerprint at: {{}}\", {:?});\n}}\n",
            fingerprint.display().to_string()
        ),
    );
    let run = project.cargo_gc(&["--unused", "run", "-p", "app"]).ok();
    assert!(!run.stderr().contains("warning: cargo-gc"), "{}", run.stderr());
    assert!(elsewhere.join("incremental/notes-2024/draft.md").is_file());
    assert!(elsewhere.join("build/thesis/fedcba9876543210/chapter2.tex").is_file());
    assert!(!elsewhere.join(".cargo-gc").exists());
    assert!(project.profile().join(".cargo-gc").is_dir(), "the build directory is still collected");
}

/// A symlink at `<profile>/incremental` or `<profile>/.cargo-gc` must never make cargo-gc
/// read, write or delete outside the build directory (#3).
#[cfg(unix)]
#[test]
fn a_symlink_at_incremental_or_cargo_gc_skips_the_profile_and_leaves_the_target_alone() {
    // 1. `<profile>/incremental` is a symlink to another directory.
    let project = Project::new();
    project.cargo(&["build"]).ok();
    let victim = project.path().join("victim");
    fs::create_dir_all(victim.join("my-documents")).unwrap();
    fs::write(victim.join("my-documents/thesis.txt"), "keep\n").unwrap();
    let incremental = project.profile().join("incremental");
    if incremental.exists() {
        fs::rename(&incremental, project.profile().join("incremental.real")).unwrap();
    }
    std::os::unix::fs::symlink(&victim, &incremental).unwrap();

    let run = project.cargo_gc(&["-v", "build"]).ok();
    assert!(run.stderr().contains("warning: cargo-gc: could not collect"), "{}", run.stderr());
    assert!(victim.join("my-documents/thesis.txt").is_file(), "victim removed:\n{}", run.stderr());
    assert!(!project.profile().join(".cargo-gc").exists());

    let dry = project.cargo_gc(&["--dry-run"]);
    assert!(!dry.0.status.success(), "{}", dry.stderr());
    assert!(dry.stderr().contains("not a real directory"), "{}", dry.stderr());
    assert!(victim.join("my-documents/thesis.txt").is_file());

    // 2. `<profile>/.cargo-gc` is a symlink to another directory with its own `trash/`.
    let project = Project::new();
    project.cargo(&["build"]).ok();
    let elsewhere = project.path().join("elsewhere");
    fs::create_dir_all(elsewhere.join("trash/precious")).unwrap();
    fs::write(elsewhere.join("trash/precious/file.txt"), "keep\n").unwrap();
    fs::create_dir_all(project.profile().join("incremental/stale-0abc")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, project.profile().join(".cargo-gc")).unwrap();

    let run = project.cargo_gc(&["-v", "build"]).ok();
    assert!(run.stderr().contains("warning: cargo-gc: could not collect"), "{}", run.stderr());
    assert!(elsewhere.join("trash/precious/file.txt").is_file(), "elsewhere/trash removed:\n{}", run.stderr());
    assert!(!elsewhere.join("lock").exists());
    assert!(!elsewhere.join("state.json").exists());
}

/// Symlinking the target directory itself (`CARGO_TARGET_DIR`) still collects real profiles
/// inside it.
#[cfg(unix)]
#[test]
fn a_symlinked_target_directory_is_still_collected() {
    let project = Project::new();
    let real_target = project.path().join("real-target");
    fs::create_dir(&real_target).unwrap();
    std::os::unix::fs::symlink(&real_target, project.path().join("target")).unwrap();

    project.cargo_gc(&["--keep", "1", "build"]).ok();
    let run = project.cargo_gc(&["--keep", "1", "build", "--features", "extra"]).ok();
    assert!(run.stderr().contains("Collected"), "{}", run.stderr());
    assert_eq!(project.units("dep"), 1);
    let standalone = project.cargo_gc(&["--dry-run"]).ok();
    assert!(standalone.stderr().contains("generation 2"), "{}", standalone.stderr());
}
